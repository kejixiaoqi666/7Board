use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use bcrypt::verify as bcrypt_verify;
use futures_util::{SinkExt, StreamExt};
use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{
    Row,
    mysql::{MySqlPool, MySqlPoolOptions, MySqlRow},
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    env,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{RwLock, broadcast};
use tower_http::trace::TraceLayer;
use uuid::Uuid;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};

mod fabric;
mod flash;

const BUILD_ID: &str = match option_env!("SEVENBOARD_BUILD_ID") {
    Some(value) => value,
    None => "local-dev",
};
const INDEX_HTML: &str = include_str!("../web/index.html");
const SESSION_TTL_SECONDS: u64 = 8 * 60 * 60;
// XBoard deployments in the field use integer Unix timestamps for
// `updated_at`, while some compatible schemas use DATETIME. These SQL
// expressions preserve optimistic-concurrency and writes for both forms
// without guessing from a stale migration version.
const UPDATED_AT_ASSIGNMENT_SQL: &str = "`updated_at` = CASE WHEN CAST(`updated_at` AS CHAR) REGEXP '^[0-9]{9,}$' THEN UNIX_TIMESTAMP() ELSE CURRENT_TIMESTAMP END";
const UPDATED_AT_UNIX_SQL: &str = "CASE WHEN CAST(`updated_at` AS CHAR) REGEXP '^[0-9]{9,}$' THEN CAST(`updated_at` AS UNSIGNED) ELSE UNIX_TIMESTAMP(`updated_at`) END";

#[derive(Clone)]
struct AppState {
    build_id: &'static str,
    started_at: u64,
    db_mode: Arc<str>,
    db_site: Arc<str>,
    db: Option<MySqlPool>,
    db_error: Arc<str>,
    write_enabled: bool,
    schema: Arc<SchemaSnapshot>,
    sessions: Arc<RwLock<HashMap<String, Session>>>,
    idempotency: Arc<RwLock<HashMap<String, (i64, u64)>>>,
    audit: Arc<RwLock<VecDeque<AuditEntry>>>,
    audit_persistence: Arc<str>,
    runtime: Arc<RwLock<fabric::RuntimeRegistry>>,
    traffic_receipts_persistent: bool,
    flash_machines: Arc<RwLock<HashMap<i64, FlashMachineSnapshot>>>,
    events: broadcast::Sender<String>,
    admin_events: broadcast::Sender<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
struct SchemaSnapshot {
    checked_at: u64,
    tables: BTreeMap<String, Vec<String>>,
    column_types: BTreeMap<String, BTreeMap<String, String>>,
    error: Option<String>,
}

impl SchemaSnapshot {
    fn has_table(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }

    fn has_column(&self, table: &str, column: &str) -> bool {
        self.tables
            .get(table)
            .is_some_and(|columns| columns.iter().any(|item| item == column))
    }

    fn is_epoch_timestamp(&self, table: &str, column: &str) -> bool {
        self.column_types
            .get(table)
            .and_then(|columns| columns.get(column))
            .map(|data_type| {
                let data_type = data_type.to_ascii_lowercase();
                data_type.contains("int")
                    || data_type.contains("decimal")
                    || data_type.contains("numeric")
                    || data_type.contains("double")
                    || data_type.contains("float")
            })
            .unwrap_or(true)
    }
}

#[derive(Clone)]
struct Session {
    user_id: i64,
    email: String,
    is_admin: bool,
    expires_at: u64,
    single_use: bool,
}

#[derive(Clone, Debug, Serialize)]
struct FlashMachineSnapshot {
    machine_id: i64,
    received_at_unix: u64,
    cpu_millis: u16,
    memory_total_bytes: Option<u64>,
    memory_used_bytes: Option<u64>,
    net_in_speed: Option<f64>,
    net_out_speed: Option<f64>,
    durable_write: bool,
}

#[derive(Clone, Debug, Serialize)]
struct AuditEntry {
    id: u64,
    at: u64,
    actor_id: i64,
    actor_email: String,
    action: String,
    resource: String,
    resource_id: Option<i64>,
    outcome: String,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    service: &'static str,
    build_id: &'static str,
    runtime: &'static str,
    uptime_seconds: u64,
}

#[derive(Serialize)]
struct Ready {
    status: &'static str,
    service: &'static str,
    build_id: &'static str,
    database: &'static str,
    reason: &'static str,
}

#[derive(Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct RegisterRequest {
    email: String,
    password: String,
    #[serde(default)]
    invite_code: Option<String>,
}

#[derive(Deserialize)]
struct ClientSubscribeQuery {
    token: Option<String>,
    target: Option<String>,
}

#[derive(Deserialize)]
struct PasswordChangeRequest {
    old_password: String,
    new_password: String,
}

#[derive(Deserialize)]
struct UserPreferenceRequest {
    remind_expire: Option<bool>,
    remind_traffic: Option<bool>,
}

#[derive(Deserialize)]
struct TransferRequest {
    transfer_amount: i64,
}

#[derive(Deserialize)]
struct OrderSaveRequest {
    plan_id: i64,
    period: String,
    coupon_code: Option<String>,
}

#[derive(Deserialize)]
struct OrderTradeRequest {
    trade_no: String,
    method: Option<i64>,
}

#[derive(Deserialize)]
struct AdminPlanSaveRequest {
    #[serde(alias = "plan_id")]
    id: Option<i64>,
    name: Option<String>,
    group_id: Option<i64>,
    transfer_enable: Option<i64>,
    prices: Option<Value>,
    sell: Option<bool>,
    show: Option<bool>,
    sort: Option<i64>,
    renew: Option<bool>,
    speed_limit: Option<i64>,
    device_limit: Option<i64>,
    capacity_limit: Option<i64>,
    reset_traffic_method: Option<i64>,
    content: Option<String>,
    tags: Option<Value>,
    force_update: Option<bool>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct AdminPlanDropRequest {
    #[serde(alias = "plan_id")]
    id: i64,
}

#[derive(Deserialize)]
struct AdminPlanSortRequest {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct AdminOrderActionRequest {
    trade_no: String,
    commission_status: Option<i64>,
}

#[derive(Deserialize)]
struct AdminUserUpdateRequest {
    #[serde(alias = "user_id")]
    id: Option<i64>,
    banned: Option<bool>,
    expired_unix: Option<i64>,
    plan_id: Option<i64>,
    group_id: Option<i64>,
    transfer_enable: Option<i64>,
    speed_limit: Option<i64>,
    device_limit: Option<i64>,
    balance: Option<i64>,
    commission_balance: Option<i64>,
    commission_type: Option<i64>,
    discount: Option<f64>,
    commission_rate: Option<f64>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct AdminCouponSaveRequest {
    #[serde(alias = "coupon_id")]
    id: Option<i64>,
    code: Option<String>,
    name: Option<String>,
    coupon_type: Option<i64>,
    value: Option<f64>,
    show: Option<bool>,
    limit_use: Option<i64>,
    limit_use_with_user: Option<i64>,
    limit_plan_ids: Option<Value>,
    limit_period: Option<Value>,
    started_unix: Option<i64>,
    ended_unix: Option<i64>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct AdminInviteSaveRequest {
    #[serde(alias = "invite_id")]
    id: Option<i64>,
    code: Option<String>,
    user_id: Option<i64>,
    status: Option<i64>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct AdminPaymentSaveRequest {
    id: Option<i64>,
    name: Option<String>,
    icon: Option<String>,
    payment: Option<String>,
    config: Option<Value>,
    notify_domain: Option<String>,
    handling_fee_fixed: Option<i64>,
    handling_fee_percent: Option<f64>,
    enable: Option<bool>,
    sort: Option<i64>,
}

#[derive(Deserialize)]
struct AdminPaymentIdRequest {
    id: i64,
}

#[derive(Deserialize)]
struct AdminPaymentSortRequest {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct PaymentFormQuery {
    payment: Option<String>,
    id: Option<i64>,
}

#[derive(Deserialize, Default)]
struct TicketFetchQuery {
    id: Option<i64>,
}

#[derive(Deserialize)]
struct TicketSaveRequest {
    subject: String,
    level: Option<i64>,
    message: String,
}

#[derive(Deserialize)]
struct TicketMessageRequest {
    id: i64,
    message: String,
}

#[derive(Deserialize)]
struct TicketIdRequest {
    id: i64,
}

#[derive(Deserialize)]
struct TicketWithdrawRequest {
    withdraw_method: String,
    withdraw_account: String,
}

#[derive(Deserialize)]
struct GiftCardCodeRequest {
    code: String,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardTemplateQuery {
    #[serde(rename = "type")]
    template_type: Option<i64>,
    status: Option<i64>,
    current: Option<u64>,
    page: Option<u64>,
    #[serde(rename = "pageSize")]
    page_size: Option<u64>,
    per_page: Option<u64>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardTemplateRequest {
    id: Option<i64>,
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "type")]
    template_type: Option<i64>,
    status: Option<bool>,
    conditions: Option<Value>,
    rewards: Option<Value>,
    limits: Option<Value>,
    special_config: Option<Value>,
    icon: Option<String>,
    background_image: Option<String>,
    theme_color: Option<String>,
    sort: Option<i64>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardGenerateRequest {
    template_id: i64,
    count: i64,
    prefix: Option<String>,
    expires_hours: Option<i64>,
    max_usage: Option<i64>,
    download_csv: Option<bool>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardCodeQuery {
    template_id: Option<i64>,
    batch_id: Option<String>,
    status: Option<i64>,
    current: Option<u64>,
    page: Option<u64>,
    #[serde(rename = "pageSize")]
    page_size: Option<u64>,
    per_page: Option<u64>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardCodeRequest {
    id: Option<i64>,
    action: Option<String>,
    expires_at: Option<i64>,
    max_usage: Option<i64>,
    status: Option<i64>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardUsageQuery {
    template_id: Option<i64>,
    user_id: Option<i64>,
    current: Option<u64>,
    page: Option<u64>,
    #[serde(rename = "pageSize")]
    page_size: Option<u64>,
    per_page: Option<u64>,
}

#[derive(Deserialize, Default)]
struct AdminGiftCardStatisticsQuery {
    start_date: Option<String>,
    end_date: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminMailTemplateQuery {
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminMailTemplateSaveRequest {
    name: String,
    subject: String,
    content: String,
}

#[derive(Deserialize, Default)]
struct AdminMailTemplateNameRequest {
    name: String,
}

#[derive(Deserialize, Default)]
struct AdminPluginListQuery {
    #[serde(rename = "type")]
    plugin_type: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminPluginCodeQuery {
    code: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminPluginConfigRequest {
    code: String,
    config: Value,
}

#[derive(Deserialize, Default)]
struct AdminThemeConfigRequest {
    name: String,
    config: Option<Value>,
}

#[derive(Deserialize, Default)]
struct GiftCardHistoryQuery {
    page: Option<i64>,
    per_page: Option<i64>,
}

#[derive(Deserialize, Default)]
struct GiftCardDetailQuery {
    id: Option<i64>,
}

#[derive(Deserialize)]
struct AdminIdRequest {
    id: i64,
}

#[derive(Deserialize, Default)]
struct AdminIdQuery {
    id: Option<i64>,
}

#[derive(Deserialize)]
struct AdminInviteUserRequest {
    #[serde(alias = "user_id")]
    id: i64,
    invite_user_id: Option<i64>,
}

#[derive(Deserialize)]
struct AdminOrderAssignRequest {
    trade_no: String,
    invite_user_id: Option<i64>,
}

#[derive(Deserialize, Default)]
struct AdminOrderDetailQuery {
    id: Option<i64>,
    trade_no: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
struct AdminContentSaveRequest {
    id: Option<i64>,
    language: Option<String>,
    category: Option<String>,
    title: Option<String>,
    content: Option<String>,
    body: Option<String>,
    sort: Option<i64>,
    show: Option<bool>,
    img_url: Option<String>,
    tags: Option<String>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize, Default)]
struct AdminSortIdsRequest {
    ids: Vec<i64>,
}

#[derive(Deserialize, Default)]
struct AdminMachineSaveRequest {
    id: Option<i64>,
    name: Option<String>,
    notes: Option<String>,
    is_active: Option<bool>,
}

#[derive(Deserialize, Default)]
struct AdminMachineIdQuery {
    id: Option<i64>,
    machine_id: Option<i64>,
    limit: Option<i64>,
    range_hours: Option<i64>,
}

#[derive(Deserialize, Default)]
struct AdminGroupSaveRequest {
    id: Option<i64>,
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminRouteSaveRequest {
    id: Option<i64>,
    remarks: Option<String>,
    #[serde(rename = "match")]
    match_value: Option<Value>,
    action: Option<String>,
    action_value: Option<Value>,
}

#[derive(Deserialize, Default)]
struct AdminEchQuery {
    public_name: Option<String>,
}

#[derive(Deserialize)]
struct InviteQuery {
    current: Option<u64>,
    page_size: Option<u64>,
}

#[derive(Deserialize)]
struct ContentQuery {
    id: Option<i64>,
    language: Option<String>,
    keyword: Option<String>,
    category: Option<String>,
    current: Option<u64>,
}

#[derive(Deserialize)]
struct TokenLoginQuery {
    token: Option<String>,
    verify: Option<String>,
}

#[derive(Deserialize)]
struct PasswordResetRequest {
    email: String,
    password: String,
    email_code: Option<String>,
}

#[derive(Deserialize, Default)]
struct QuickLoginRequest {
    redirect: Option<String>,
    auth_data: Option<String>,
}

#[derive(Deserialize)]
struct MailLinkRequest {
    email: String,
    redirect: Option<String>,
}

#[derive(Deserialize, Default)]
struct CommPvRequest {
    invite_code: Option<String>,
}

#[derive(Deserialize, Default)]
struct TidalabConfigQuery {
    token: Option<String>,
    machine_id: Option<String>,
    node_id: Option<String>,
    node_type: Option<String>,
    local_port: Option<String>,
}

impl TidalabConfigQuery {
    fn auth(&self) -> flash::Auth {
        flash::Auth {
            token: self.token.clone(),
            machine_id: self
                .machine_id
                .as_deref()
                .and_then(|value| value.parse().ok()),
            node_id: self.node_id.as_deref().and_then(|value| value.parse().ok()),
            node_type: self.node_type.clone(),
        }
    }

    fn local_port(&self) -> Option<i64> {
        self.local_port
            .as_deref()
            .and_then(|value| value.parse().ok())
    }
}

#[derive(Deserialize, Default)]
struct TelegramWebhookQuery {
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct SessionRemoveRequest {
    session_id: String,
}

#[derive(Serialize)]
struct LoginResponse {
    token: String,
    expires_at: u64,
    user_id: i64,
    is_admin: bool,
    read_only: bool,
}

#[derive(Serialize)]
struct MeResponse {
    user_id: i64,
    email: String,
    is_admin: bool,
    read_only: bool,
    database_site: String,
}

#[derive(Serialize)]
struct SummaryResponse {
    database_site: String,
    read_only: bool,
    nodes: i64,
    users: i64,
    orders: i64,
    load_history: i64,
    write_enabled: bool,
}

#[derive(Deserialize)]
struct NodeQuery {
    limit: Option<u64>,
    cursor: Option<i64>,
    q: Option<String>,
    enabled: Option<bool>,
    shown: Option<bool>,
    node_type: Option<String>,
}

#[derive(Serialize)]
struct NodeRow {
    id: i64,
    logical_id: i64,
    logical_id_source: String,
    machine_id: Option<i64>,
    node_type: String,
    name: String,
    host: Option<String>,
    port: Option<i64>,
    server_port: Option<i64>,
    enabled: bool,
    shown: bool,
    sort: i64,
    updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct FabricQuery {
    limit: Option<u64>,
    cursor: Option<i64>,
}

#[derive(Serialize)]
struct LogicalNodeSummary {
    logical_id: i64,
    logical_id_source: String,
    display_name: String,
    member_count: i64,
    enabled_members: i64,
    runtime: fabric::LogicalRuntimeAggregate,
}

#[derive(Serialize)]
struct LogicalNodesResponse {
    database_site: String,
    read_only: bool,
    mapping: String,
    count: usize,
    next_cursor: Option<i64>,
    nodes: Vec<LogicalNodeSummary>,
}

#[derive(Serialize)]
struct LogicalNodeDetailResponse {
    database_site: String,
    read_only: bool,
    node: LogicalNodeSummary,
    members: Vec<NodeRow>,
    runtime_members: Vec<fabric::RuntimeMemberView>,
}

#[derive(Serialize)]
struct NodesResponse {
    database_site: String,
    read_only: bool,
    count: usize,
    next_cursor: Option<i64>,
    nodes: Vec<NodeRow>,
}

#[derive(Serialize)]
struct NodeDetailResponse {
    database_site: String,
    read_only: bool,
    node: NodeRow,
    config: Option<NodeConfigView>,
    fields_present: Vec<String>,
    sensitive_fields_hidden: bool,
}

#[derive(Serialize)]
struct NodeConfigView {
    node_type: String,
    protocol_settings: Value,
    cert_config: Value,
    custom_outbounds: Value,
    custom_routes: Value,
    group_ids: Value,
    effective_node_config: Value,
    secret_values_redacted: bool,
}

#[derive(Deserialize, Serialize)]
struct NodePatchRequest {
    #[serde(rename = "type", alias = "node_type")]
    node_type: Option<String>,
    name: Option<String>,
    host: Option<String>,
    port: Option<i64>,
    server_port: Option<i64>,
    enabled: Option<bool>,
    shown: Option<bool>,
    sort: Option<i64>,
    #[serde(alias = "protocol_settings")]
    protocol_settings_patch: Option<Value>,
    #[serde(alias = "cert_config")]
    cert_config_patch: Option<Value>,
    custom_outbounds: Option<Value>,
    custom_routes: Option<Value>,
    group_ids: Option<Value>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct NodeBulkRequest {
    ids: Vec<i64>,
    enabled: Option<bool>,
    shown: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct NodeReorderRequest {
    id: i64,
    before_id: Option<i64>,
    after_id: Option<i64>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct UserStatusPatch {
    banned: Option<bool>,
    expired_unix: Option<i64>,
    expected_updated_unix: Option<i64>,
}

#[derive(Deserialize)]
struct ResourceQuery {
    limit: Option<u64>,
    cursor: Option<i64>,
    search: Option<String>,
}

#[derive(Deserialize)]
struct V2PageQuery {
    current: Option<u64>,
    #[serde(rename = "pageSize")]
    page_size: Option<u64>,
    search: Option<String>,
}

#[derive(Deserialize, Default)]
struct AdminStatQuery {
    start: Option<i64>,
    end: Option<i64>,
    start_date: Option<String>,
    end_date: Option<String>,
    #[serde(rename = "type")]
    record_type: Option<String>,
    limit: Option<u64>,
    current: Option<u64>,
    #[serde(rename = "pageSize")]
    page_size: Option<u64>,
    user_id: Option<i64>,
}

#[derive(Serialize)]
struct ResourceRowsResponse {
    database_site: String,
    read_only: bool,
    resource: &'static str,
    count: usize,
    next_cursor: Option<i64>,
    items: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct WsAuth {
    #[serde(rename = "type")]
    message_type: String,
    token: String,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/v1/meta", get(meta))
        .route("/api/v1/admin/login", post(admin_login))
        .route("/api/v1/passport/auth/login", post(passport_login))
        .route("/api/v1/passport/auth/register", post(passport_register))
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
        .route("/api/v1/passport/auth/forget", post(passport_forget))
        .route("/api/v1/passport/comm/pv", post(passport_comm_pv))
        .route(
            "/api/v1/passport/comm/sendEmailVerify",
            post(passport_send_email_verify),
        )
        .route("/api/v1/admin/me", get(admin_me))
        .route("/api/v1/admin/summary", get(admin_summary))
        .route("/api/v1/admin/capabilities", get(admin_capabilities))
        .route("/api/v1/admin/schema", get(admin_schema))
        .route("/api/v1/admin/nodes", get(admin_nodes))
        .route("/api/v1/nodes", get(admin_nodes))
        .route(
            "/api/v1/admin/nodes/{id}",
            get(admin_node).post(admin_node_patch),
        )
        .route("/api/v1/admin/nodes/bulk", post(admin_nodes_bulk))
        .route("/api/v1/admin/nodes/reorder", post(admin_nodes_reorder))
        .route("/api/v1/admin/nodes/{id}/events", get(admin_node_events))
        .route("/api/v1/nodes/{id}", get(admin_node).post(admin_node_patch))
        .route("/api/v1/nodes/bulk", post(admin_nodes_bulk))
        .route("/api/v1/nodes/reorder", post(admin_nodes_reorder))
        .route("/api/v1/admin/users", get(admin_users))
        .route("/api/v1/admin/subscriptions", get(admin_subscriptions))
        .route("/api/v1/admin/users/{id}/status", post(admin_user_status))
        .route("/api/v1/admin/users/{id}", post(admin_user_update_path))
        .route("/api/v2/admin/user/update", post(admin_user_update))
        .route("/api/v2/admin/user/ban", post(admin_user_update))
        .route("/api/v1/admin/orders", get(admin_orders))
        .route(
            "/api/v1/admin/plans",
            get(admin_plans).post(admin_plan_save),
        )
        .route("/api/v1/admin/plans/sort", post(admin_plan_sort))
        .route("/api/v1/admin/plans/drop", post(admin_plan_drop))
        .route(
            "/api/v1/admin/plans/{id}",
            get(admin_plan_detail).post(admin_plan_update_path),
        )
        .route("/api/v2/admin/plan/fetch", get(admin_plan_fetch_v2))
        .route("/api/v2/{secure}/plan/fetch", get(admin_plan_fetch_v2_path))
        .route("/api/v2/admin/plan/save", post(admin_plan_save))
        .route("/api/v2/{secure}/plan/save", post(admin_plan_save_path))
        .route("/api/v2/admin/plan/drop", post(admin_plan_drop))
        .route("/api/v2/{secure}/plan/drop", post(admin_plan_drop_path))
        .route("/api/v2/admin/plan/update", post(admin_plan_save))
        .route("/api/v2/{secure}/plan/update", post(admin_plan_save_path))
        .route("/api/v2/admin/plan/sort", post(admin_plan_sort))
        .route("/api/v2/{secure}/plan/sort", post(admin_plan_sort_path))
        .route("/api/v2/{secure}/user/fetch", get(admin_user_fetch_v2_path))
        .route(
            "/api/v2/{secure}/user/getUserInfoById",
            get(admin_user_info_by_id_v2_path).post(admin_user_info_by_id_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/resetSecret",
            post(admin_user_reset_secret_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/destroy",
            post(admin_user_destroy_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/setInviteUser",
            post(admin_user_set_invite_user_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/dumpCSV",
            get(admin_user_dump_csv_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/sendMail",
            post(admin_user_send_mail_v2_path),
        )
        .route(
            "/api/v2/{secure}/user/generate",
            post(admin_user_generate_v2_path),
        )
        .route("/api/v2/{secure}/user/update", post(admin_user_update))
        .route("/api/v2/{secure}/user/ban", post(admin_user_update))
        .route("/api/v2/{secure}/user/assign", post(admin_user_update))
        .route(
            "/api/v2/{secure}/order/fetch",
            get(admin_order_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/order/detail",
            get(admin_order_detail_v2_path),
        )
        .route(
            "/api/v2/{secure}/order/assign",
            post(admin_order_assign_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/fetch",
            get(admin_coupon_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/show",
            get(admin_coupon_show_v2_path).post(admin_coupon_show_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/generate",
            post(admin_coupon_generate_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/update",
            post(admin_coupon_update_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/save",
            post(admin_coupon_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/coupon/drop",
            post(admin_coupon_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/templates",
            get(admin_gift_card_templates_v2_path).post(admin_gift_card_templates_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/create-template",
            post(admin_gift_card_create_template_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/update-template",
            post(admin_gift_card_update_template_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/delete-template",
            post(admin_gift_card_delete_template_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/generate-codes",
            post(admin_gift_card_generate_codes_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/codes",
            get(admin_gift_card_codes_v2_path).post(admin_gift_card_codes_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/toggle-code",
            post(admin_gift_card_toggle_code_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/export-codes",
            get(admin_gift_card_export_codes_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/update-code",
            post(admin_gift_card_update_code_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/delete-code",
            post(admin_gift_card_delete_code_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/usages",
            get(admin_gift_card_usages_v2_path).post(admin_gift_card_usages_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/statistics",
            get(admin_gift_card_statistics_v2_path).post(admin_gift_card_statistics_v2_path),
        )
        .route(
            "/api/v2/{secure}/gift-card/types",
            get(admin_gift_card_types_v2_path),
        )
        .route(
            "/api/v2/{secure}/mail/template/list",
            get(admin_mail_template_list_v2_path),
        )
        .route(
            "/api/v2/{secure}/mail/template/get",
            get(admin_mail_template_get_v2_path),
        )
        .route(
            "/api/v2/{secure}/mail/template/save",
            post(admin_mail_template_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/mail/template/reset",
            post(admin_mail_template_reset_v2_path),
        )
        .route(
            "/api/v2/{secure}/mail/template/test",
            post(admin_mail_template_test_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/types",
            get(admin_plugin_types_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/getPlugins",
            get(admin_plugin_list_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/config",
            get(admin_plugin_config_get_v2_path).post(admin_plugin_config_update_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/install",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/uninstall",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/enable",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/disable",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/upgrade",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/delete",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/plugin/upload",
            post(admin_plugin_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/theme/getThemes",
            get(admin_theme_list_v2_path),
        )
        .route(
            "/api/v2/{secure}/theme/getThemeConfig",
            post(admin_theme_config_get_v2_path),
        )
        .route(
            "/api/v2/{secure}/theme/upload",
            post(admin_theme_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/theme/delete",
            post(admin_theme_runtime_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/theme/saveThemeConfig",
            post(admin_theme_config_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/invite/fetch",
            get(admin_invite_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/invite/save",
            post(admin_invite_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/invite/drop",
            post(admin_invite_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/fetch",
            get(admin_notice_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/show",
            post(admin_notice_show_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/save",
            post(admin_notice_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/update",
            post(admin_notice_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/drop",
            post(admin_notice_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/notice/sort",
            post(admin_notice_sort_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/fetch",
            get(admin_knowledge_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/getCategory",
            get(admin_knowledge_categories_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/show",
            post(admin_knowledge_show_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/save",
            post(admin_knowledge_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/drop",
            post(admin_knowledge_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/knowledge/sort",
            post(admin_knowledge_sort_v2_path),
        )
        .route(
            "/api/v2/{secure}/ticket/fetch",
            get(admin_ticket_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/ticket/reply",
            post(admin_ticket_reply_v2_path),
        )
        .route(
            "/api/v2/{secure}/ticket/close",
            post(admin_ticket_close_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/getNodes",
            get(admin_nodes_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/sort",
            post(admin_server_manage_sort_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/save",
            post(admin_server_manage_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/update",
            post(admin_server_manage_update_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/drop",
            post(admin_server_manage_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/batchDelete",
            post(admin_server_manage_batch_delete_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/resetTraffic",
            post(admin_server_manage_reset_traffic_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/batchResetTraffic",
            post(admin_server_manage_batch_reset_traffic_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/batchUpdate",
            post(admin_server_manage_batch_update_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/copy",
            post(admin_server_manage_copy_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/manage/generateEchKey",
            get(admin_server_manage_generate_ech_key_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/group/fetch",
            get(admin_server_group_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/group/save",
            post(admin_server_group_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/group/drop",
            post(admin_server_group_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/fetch",
            get(admin_server_machine_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/save",
            post(admin_server_machine_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/resetToken",
            post(admin_server_machine_reset_token_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/getToken",
            get(admin_server_machine_get_token_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/installCommand",
            get(admin_server_machine_install_command_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/drop",
            post(admin_server_machine_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/nodes",
            get(admin_server_machine_nodes_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/machine/history",
            get(admin_server_machine_history_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/route/fetch",
            get(admin_server_route_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/route/save",
            post(admin_server_route_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/server/route/drop",
            post(admin_server_route_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/fetch",
            get(admin_config_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/save",
            post(admin_config_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/testSendMail",
            post(admin_config_test_send_mail_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/getEmailTemplate",
            get(admin_config_email_template_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/getThemeTemplate",
            get(admin_config_theme_template_v2_path),
        )
        .route(
            "/api/v2/{secure}/config/setTelegramWebhook",
            post(admin_config_telegram_webhook_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getOverride",
            get(admin_stat_override_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getStats",
            get(admin_stat_stats_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getOrder",
            get(admin_stat_order_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getRanking",
            get(admin_stat_ranking_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getServerLastRank",
            get(admin_stat_server_rank_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getServerYesterdayRank",
            get(admin_stat_server_yesterday_rank_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getStatRecord",
            get(admin_stat_record_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getStatUser",
            get(admin_stat_user_v2_path).post(admin_stat_user_post_v2_path),
        )
        .route(
            "/api/v2/{secure}/stat/getTrafficRank",
            get(admin_stat_traffic_rank_v2_path),
        )
        .route(
            "/api/v2/{secure}/system/getSystemStatus",
            get(admin_system_status_v2_path),
        )
        .route(
            "/api/v2/{secure}/system/getQueueStats",
            get(admin_system_queue_stats_v2_path),
        )
        .route(
            "/api/v2/{secure}/system/getQueueWorkload",
            get(admin_system_queue_workload_v2_path),
        )
        .route(
            "/api/v2/{secure}/system/getHorizonFailedJobs",
            get(admin_system_failed_jobs_v2_path),
        )
        .route(
            "/api/v2/{secure}/system/getAuditLog",
            get(admin_system_audit_log_v2_path),
        )
        .route(
            "/api/v2/{secure}/traffic-reset/logs",
            get(admin_traffic_reset_logs_v2_path),
        )
        .route(
            "/api/v2/{secure}/traffic-reset/stats",
            get(admin_traffic_reset_stats_v2_path),
        )
        .route(
            "/api/v2/{secure}/traffic-reset/reset-user",
            post(admin_traffic_reset_user_v2_path),
        )
        .route(
            "/api/v2/{secure}/traffic-reset/user/{userId}/history",
            get(admin_traffic_reset_user_history_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/fetch",
            get(admin_payment_fetch_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/getPaymentMethods",
            get(admin_payment_methods_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/getPaymentForm",
            post(admin_payment_form_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/save",
            post(admin_payment_save_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/show",
            post(admin_payment_show_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/drop",
            post(admin_payment_drop_v2_path),
        )
        .route(
            "/api/v2/{secure}/payment/sort",
            post(admin_payment_sort_v2_path),
        )
        .route("/api/v2/admin/order/update", post(admin_order_update))
        .route(
            "/api/v2/{secure}/order/update",
            post(admin_order_update_path),
        )
        .route("/api/v2/admin/order/paid", post(admin_order_paid))
        .route("/api/v2/{secure}/order/paid", post(admin_order_paid_path))
        .route("/api/v2/admin/order/cancel", post(admin_order_cancel))
        .route(
            "/api/v2/{secure}/order/cancel",
            post(admin_order_cancel_path),
        )
        .route("/api/v1/guest/plan/fetch", get(guest_plans))
        .route("/api/v1/guest/comm/config", get(guest_comm_config))
        .route(
            "/api/v1/guest/payment/notify/{method}/{uuid}",
            get(guest_payment_notify).post(guest_payment_notify),
        )
        .route("/api/v1/client/app/getConfig", get(client_app_config))
        .route("/api/v1/client/app/getVersion", get(client_app_version))
        .route("/api/v1/user/checkLogin", get(user_check_login))
        .route("/api/v1/user/info", get(user_info))
        .route(
            "/api/v1/user/getQuickLoginUrl",
            post(user_get_quick_login_url),
        )
        .route("/api/v1/user/getSubscribe", get(user_subscribe))
        .route("/api/v1/user/resetSecurity", get(user_reset_security))
        .route("/api/v1/user/changePassword", post(user_change_password))
        .route("/api/v1/user/update", post(user_update))
        .route("/api/v1/user/getStat", get(user_stat))
        .route("/api/v1/user/transfer", post(user_transfer))
        .route("/api/v1/user/getActiveSession", get(user_active_sessions))
        .route(
            "/api/v1/user/removeActiveSession",
            post(user_remove_session),
        )
        .route("/api/v1/user/notice/fetch", get(user_notices))
        .route("/api/v1/user/knowledge/fetch", get(user_knowledge))
        .route(
            "/api/v1/user/knowledge/getCategory",
            get(user_knowledge_categories),
        )
        .route("/api/v1/user/stat/getTrafficLog", get(user_traffic_log))
        .route("/api/v1/user/comm/config", get(user_comm_config))
        .route(
            "/api/v1/user/telegram/getBotInfo",
            get(user_telegram_get_bot_info),
        )
        .route(
            "/api/v1/user/comm/getStripePublicKey",
            post(user_stripe_key),
        )
        .route("/api/v1/user/ticket/fetch", get(user_ticket_fetch))
        .route("/api/v1/user/ticket/save", post(user_ticket_save))
        .route("/api/v1/user/ticket/reply", post(user_ticket_reply))
        .route("/api/v1/user/ticket/close", post(user_ticket_close))
        .route("/api/v1/user/ticket/withdraw", post(user_ticket_withdraw))
        .route("/api/v1/user/gift-card/check", post(user_gift_card_check))
        .route("/api/v1/user/gift-card/redeem", post(user_gift_card_redeem))
        .route(
            "/api/v1/user/gift-card/history",
            get(user_gift_card_history),
        )
        .route("/api/v1/user/gift-card/detail", get(user_gift_card_detail))
        .route("/api/v1/user/gift-card/types", get(user_gift_card_types))
        .route("/api/v1/user/plan/fetch", get(user_plans))
        .route("/api/v1/user/server/fetch", get(user_servers))
        .route("/api/v1/user/order/fetch", get(user_orders))
        .route("/api/v1/user/order/save", post(user_order_save))
        .route("/api/v1/user/order/checkout", post(user_order_checkout))
        .route("/api/v1/user/order/check", get(user_order_check))
        .route("/api/v1/user/order/detail", get(user_order_detail))
        .route(
            "/api/v1/user/order/getPaymentMethod",
            get(user_payment_methods),
        )
        .route("/api/v1/user/order/cancel", post(user_order_cancel))
        .route("/api/v1/user/invite/save", get(user_invite_save))
        .route("/api/v1/user/invite/fetch", get(user_invite_fetch))
        .route("/api/v1/user/invite/details", get(user_invite_details))
        .route("/api/v1/user/coupon/check", post(user_coupon_check))
        .route("/api/v1/client/subscribe", get(client_subscribe))
        .route("/api/v1/admin/traffic/summary", get(admin_traffic_summary))
        .route(
            "/api/v1/admin/fabric/logical-nodes",
            get(admin_fabric_logical_nodes),
        )
        .route(
            "/api/v1/admin/fabric/logical-nodes/{id}",
            get(admin_fabric_logical_node),
        )
        .route(
            "/api/v1/admin/fabric/runtime/heartbeat",
            post(runtime_heartbeat),
        )
        .route(
            "/api/v1/admin/fabric/traffic/batches",
            post(runtime_traffic_batch),
        )
        // The node-facing metering path is separate from the administrator
        // namespace.  Keep the old route above for canary compatibility, but
        // make the durable accounting contract explicit for new 7Node builds.
        .route("/api/v1/node/traffic/batches", post(runtime_traffic_batch))
        // XBoard V2 clients reuse the V1 passport and client contracts. Keep
        // both prefixes live so a portal can switch its base path without a
        // second authentication implementation.
        .route("/api/v2/passport/auth/login", post(passport_login))
        .route("/api/v2/passport/auth/register", post(passport_register))
        .route(
            "/api/v2/passport/auth/getQuickLoginUrl",
            post(passport_get_quick_login_url),
        )
        .route(
            "/api/v2/passport/auth/loginWithMailLink",
            post(passport_login_with_mail_link),
        )
        .route("/api/v2/passport/auth/forget", post(passport_forget))
        .route("/api/v2/passport/comm/pv", post(passport_comm_pv))
        .route(
            "/api/v2/passport/comm/sendEmailVerify",
            post(passport_send_email_verify),
        )
        .route(
            "/api/v2/passport/auth/token2Login",
            get(passport_token2_login),
        )
        .route("/api/v2/client/app/getConfig", get(client_app_config))
        .route("/api/v2/client/app/getVersion", get(client_app_version))
        .route("/api/v2/user/info", get(user_info))
        .route("/api/v2/user/resetSecurity", get(user_reset_security))
        // Flash/XBoard v2 node wire contract.  These endpoints are consumed
        // by 7Node and intentionally use machine/node tokens rather than an
        // administrator session.
        .route("/api/v2/server/handshake", post(flash_handshake))
        .route("/api/v2/server/machine/nodes", post(flash_machine_nodes))
        .route("/api/v2/server/config", get(flash_config))
        .route("/api/v2/server/user", get(flash_users))
        .route("/api/v2/server/report", post(flash_report))
        .route("/api/v2/server/machine/status", post(flash_machine_status))
        .route("/api/v2/server/push", post(flash_legacy_push))
        .route("/api/v2/server/alive", post(flash_legacy_alive))
        .route("/api/v2/server/alivelist", get(flash_alivelist))
        .route("/api/v2/server/status", post(flash_machine_status))
        // Legacy single-node REST fallback used by older XBoard clients.
        .route("/api/v1/server/UniProxy/config", get(flash_config))
        .route("/api/v1/server/UniProxy/user", get(flash_users))
        .route("/api/v1/server/UniProxy/push", post(flash_legacy_push))
        .route("/api/v1/server/UniProxy/alive", post(flash_legacy_alive))
        .route("/api/v1/server/UniProxy/alivelist", get(flash_alivelist))
        .route("/api/v1/server/UniProxy/status", post(flash_machine_status))
        .route(
            "/api/v1/server/ShadowsocksTidalab/user",
            get(tidalab_shadowsocks_user),
        )
        .route(
            "/api/v1/server/ShadowsocksTidalab/submit",
            post(tidalab_shadowsocks_submit),
        )
        .route(
            "/api/v1/server/TrojanTidalab/user",
            get(tidalab_trojan_user),
        )
        .route(
            "/api/v1/server/TrojanTidalab/config",
            get(tidalab_trojan_config),
        )
        .route(
            "/api/v1/server/TrojanTidalab/submit",
            post(tidalab_trojan_submit),
        )
        .route("/api/v1/guest/telegram/webhook", post(telegram_webhook))
        .route("/api/v1/admin/audit", get(admin_audit))
        .route("/ws/status", get(ws_status))
        .route("/ws/admin", get(ws_admin))
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn healthz(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        status: "ok",
        service: "7board",
        build_id: state.build_id,
        runtime: "rust",
        uptime_seconds: now_unix().saturating_sub(state.started_at),
    })
}

async fn readyz(State(state): State<AppState>) -> Response {
    if state.db.is_some() {
        return (
            StatusCode::OK,
            Json(Ready {
                status: if state.write_enabled {
                    "ok"
                } else {
                    "degraded"
                },
                service: "7board",
                build_id: state.build_id,
                database: if state.write_enabled {
                    "mysql-write"
                } else {
                    "mysql-shadow"
                },
                reason: if state.write_enabled {
                    "database is connected and guarded write APIs are enabled"
                } else {
                    "read-only shadow reader is connected; write APIs are disabled"
                },
            }),
        )
            .into_response();
    }

    let (database, reason) = if state.db_mode.as_ref() == "mysql-shadow" {
        (
            "unavailable",
            "mysql shadow reader is configured but the connection is unavailable",
        )
    } else {
        (
            "unconfigured",
            "7Board canary has no database connection and cannot claim admin acceptance",
        )
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(Ready {
            status: "blocked",
            service: "7board",
            build_id: state.build_id,
            database,
            reason,
        }),
    )
        .into_response()
}

async fn meta(State(state): State<AppState>) -> Json<serde_json::Value> {
    let runtime_members = state.runtime.read().await.runtime_member_count(now_unix());
    Json(json!({
        "service": "7board",
        "build_id": state.build_id,
        "runtime": "rust",
        "database_mode": state.db_mode.as_ref(),
        "database_site": state.db_site.as_ref(),
        "database_connected": state.db.is_some(),
        "database_read_only": read_only(&state),
        "redis_required": false,
        "php_required": false,
        "write_apis": state.write_enabled,
        "multi_vps": {
            "runtime_members": runtime_members,
            "flash_machine_snapshots": state.flash_machines.read().await.len(),
            "lease_seconds": fabric::RUNTIME_LEASE_SECONDS,
            "traffic_batch_records_max": fabric::MAX_TRAFFIC_RECORDS_PER_BATCH,
            "report_endpoint_enabled": runtime_report_key().is_some(),
            "traffic_receipts_persistent": state.traffic_receipts_persistent,
            "traffic_receipt_store": if state.traffic_receipts_persistent { "mysql" } else { "bounded_memory" }
        },
        "schema_checked_at": state.schema.checked_at,
        "schema_error": state.schema.error.as_deref(),
        "websocket": {
            "public_path": "/ws/status",
            "admin_path": "/ws/admin",
            "bounded_events": 64,
            "payload": "heartbeat-and-change-snapshot"
        },
        "admin_data": if state.db.is_some() {
            if state.write_enabled { "mysql-write-model" } else { "mysql-shadow-read-model" }
        } else { "not_connected" },
        "db_error": state.db_error.as_ref()
    }))
}

fn api_error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn api_error_owned(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

/// XBoard's public API uses a stable envelope (`status` is a string).  Keep
/// this separate from the panel's diagnostic responses so existing portals
/// can switch their base URL without a response-shape rewrite.
fn xboard_success(data: Value) -> Response {
    Json(json!({
        "status": "success",
        "message": "Success",
        "data": data,
        "error": null
    }))
    .into_response()
}

fn xboard_failure(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "status": "fail",
            "message": message.into(),
            "data": null,
            "error": null
        })),
    )
        .into_response()
}

async fn issue_session(
    state: &AppState,
    user_id: i64,
    email: String,
    is_admin: bool,
) -> (String, u64) {
    let token = Uuid::new_v4().to_string();
    let expires_at = now_unix() + SESSION_TTL_SECONDS;
    let mut sessions = state.sessions.write().await;
    if sessions.len() >= 1024
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, session)| session.expires_at)
            .map(|(token, _)| token.clone())
    {
        sessions.remove(&oldest);
    }
    sessions.insert(
        token.clone(),
        Session {
            user_id,
            email,
            is_admin,
            expires_at,
            single_use: false,
        },
    );
    (token, expires_at)
}

async fn database_setting(pool: &MySqlPool, schema: &SchemaSnapshot, name: &str) -> Option<String> {
    if !schema.has_table("v2_settings")
        || !schema.has_column("v2_settings", "name")
        || !schema.has_column("v2_settings", "value")
    {
        return None;
    }
    sqlx::query("SELECT CAST(`value` AS CHAR) AS value FROM v2_settings WHERE `name` = ? LIMIT 1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row_string(&row, "value"))
}

async fn database_settings(pool: &MySqlPool, schema: &SchemaSnapshot) -> BTreeMap<String, Value> {
    if !schema.has_table("v2_settings")
        || !schema.has_column("v2_settings", "name")
        || !schema.has_column("v2_settings", "value")
    {
        return BTreeMap::new();
    }
    let rows = match sqlx::query(
        "SELECT CAST(`name` AS CHAR) AS name, CAST(`value` AS CHAR) AS value FROM v2_settings",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return BTreeMap::new(),
    };
    rows.into_iter()
        .filter_map(|row| {
            let name = row_string(&row, "name")?;
            let value = row_string(&row, "value")
                .and_then(|value| serde_json::from_str::<Value>(&value).ok())
                .unwrap_or_else(|| json!(row_string(&row, "value").unwrap_or_default()));
            Some((name, value))
        })
        .collect()
}

fn setting_value<'a>(settings: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a Value> {
    settings.get(key)
}

fn setting_bool_value(value: Option<&str>, default: bool) -> bool {
    let Some(value) = value.map(str::trim) else {
        return default;
    };
    if let Ok(parsed) = serde_json::from_str::<Value>(value) {
        return match parsed {
            Value::Bool(value) => value,
            Value::Number(value) => value.as_i64().unwrap_or(0) != 0,
            Value::String(value) => setting_bool_value(Some(&value), default),
            _ => default,
        };
    }
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn xboard_auth_data(
    session_token: &str,
    subscription_token: Option<String>,
    is_admin: bool,
) -> Value {
    json!({
        "token": subscription_token.unwrap_or_default(),
        "auth_data": format!("Bearer {session_token}"),
        "is_admin": is_admin
    })
}

fn read_only(state: &AppState) -> bool {
    !state.write_enabled
}

fn write_disabled_response(state: &AppState) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "write_apis_disabled",
            "read_only": read_only(state),
            "database_mode": state.db_mode.as_ref(),
            "reason": "set SEVENBOARD_DB_MODE=mysql-write and SEVENBOARD_WRITE_ENABLED=true in an isolated environment"
        })),
    )
        .into_response()
}

async fn load_persisted_audit(
    pool: &MySqlPool,
    audit: &mut VecDeque<AuditEntry>,
) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, at_unix, actor_id, actor_email, action, resource, resource_id, outcome \
         FROM sevenboard_audit_events ORDER BY id DESC LIMIT 1024",
    )
    .fetch_all(pool)
    .await?;
    for row in rows.into_iter().rev() {
        let Some(id) = row_u64(&row, "id") else {
            continue;
        };
        let Some(at) = row_u64(&row, "at_unix") else {
            continue;
        };
        let Some(actor_id) = row_i64(&row, "actor_id") else {
            continue;
        };
        let Some(actor_email) = row_string(&row, "actor_email") else {
            continue;
        };
        let Some(action) = row_string(&row, "action") else {
            continue;
        };
        let Some(resource) = row_string(&row, "resource") else {
            continue;
        };
        let Some(outcome) = row_string(&row, "outcome") else {
            continue;
        };
        audit.push_back(AuditEntry {
            id,
            at,
            actor_id,
            actor_email,
            action,
            resource,
            resource_id: row_i64(&row, "resource_id"),
            outcome,
        });
    }
    Ok(())
}

async fn record_audit(
    state: &AppState,
    actor: &Session,
    action: &str,
    resource: &str,
    resource_id: Option<i64>,
    outcome: &str,
) {
    let at = now_unix();
    let persisted_id = if state.write_enabled && state.schema.has_table("sevenboard_audit_events") {
        if let Some(pool) = state.db.as_ref() {
            sqlx::query(
                "INSERT INTO sevenboard_audit_events \
                     (at_unix, actor_id, actor_email, action, resource, resource_id, outcome) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(at)
            .bind(actor.user_id)
            .bind(&actor.email)
            .bind(action)
            .bind(resource)
            .bind(resource_id)
            .bind(outcome)
            .execute(pool)
            .await
            .ok()
            .map(|result| result.last_insert_id())
            .filter(|id| *id > 0)
        } else {
            None
        }
    } else {
        None
    };
    let mut audit = state.audit.write().await;
    let next_id = persisted_id
        .or_else(|| audit.back().map(|entry| entry.id + 1))
        .unwrap_or(1);
    if audit.len() >= 1024 {
        audit.pop_front();
    }
    audit.push_back(AuditEntry {
        id: next_id,
        at,
        actor_id: actor.user_id,
        actor_email: actor.email.clone(),
        action: action.to_owned(),
        resource: resource.to_owned(),
        resource_id,
        outcome: outcome.to_owned(),
    });
}

async fn claim_idempotency(
    state: &AppState,
    headers: &HeaderMap,
    actor_id: i64,
) -> Option<Response> {
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if key.len() > 200 || key.chars().any(char::is_control) {
        return Some(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
        ));
    }
    let now = now_unix();
    let mut keys = state.idempotency.write().await;
    keys.retain(|_, (_, expires_at)| *expires_at > now);
    if let Some((owner, _)) = keys.get(key) {
        return Some(api_error_owned(
            StatusCode::CONFLICT,
            if *owner == actor_id {
                "idempotency_key_replayed"
            } else {
                "idempotency_key_in_use"
            },
        ));
    }
    keys.insert(key.to_owned(), (actor_id, now + 24 * 60 * 60));
    None
}

fn validate_text(value: &str, field: &str, max_len: usize) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{field} cannot be empty"));
    }
    if value.len() > max_len {
        return Err(format!("{field} exceeds {max_len} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{field} contains control characters"));
    }
    Ok(value.to_owned())
}

fn validate_port(value: i64, field: &str) -> Result<i64, String> {
    if (1..=65_535).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{field} must be between 1 and 65535"))
    }
}

fn parse_bool_env(name: &str) -> bool {
    env::var(name)
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
}

async fn session_for_token(state: &AppState, token: &str) -> Option<Session> {
    let mut sessions = state.sessions.write().await;
    let session = sessions.get(token).cloned();
    match session {
        Some(session) if session.expires_at > now_unix() => Some(session),
        Some(_) => {
            sessions.remove(token);
            None
        }
        None => None,
    }
}

async fn require_session(headers: &HeaderMap, state: &AppState) -> Result<Session, Response> {
    let token = bearer_token(headers)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "missing bearer token"))?;
    match session_for_token(state, &token).await {
        Some(session) if session.is_admin && !session.single_use => Ok(session),
        Some(_) => Err(api_error(
            StatusCode::FORBIDDEN,
            "administrator session required",
        )),
        None => Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired session",
        )),
    }
}

async fn require_user_session(headers: &HeaderMap, state: &AppState) -> Result<Session, Response> {
    let token = bearer_token(headers)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "missing bearer token"))?;
    match session_for_token(state, &token).await {
        Some(session) if !session.single_use => Ok(session),
        _ => Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired session",
        )),
    }
}

fn php_compatible_password_verify(
    algorithm: Option<&str>,
    salt: Option<&str>,
    password: &str,
    stored_hash: &str,
) -> bool {
    let algo = algorithm.unwrap_or("").trim().to_ascii_lowercase();
    match algo.as_str() {
        "md5" => {
            let mut hasher = Md5::new();
            hasher.update(password.as_bytes());
            format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(stored_hash)
        }
        "sha256" => {
            let mut hasher = Sha256::new();
            hasher.update(password.as_bytes());
            format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(stored_hash)
        }
        "md5salt" => {
            let mut hasher = Md5::new();
            hasher.update(password.as_bytes());
            hasher.update(salt.unwrap_or("").as_bytes());
            format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(stored_hash)
        }
        "sha256salt" => {
            let mut hasher = Sha256::new();
            hasher.update(password.as_bytes());
            hasher.update(salt.unwrap_or("").as_bytes());
            format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(stored_hash)
        }
        _ => bcrypt_verify(password, stored_hash).unwrap_or(false),
    }
}

async fn admin_login(State(state): State<AppState>, Json(payload): Json<LoginRequest>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "mysql shadow reader is not ready",
        );
    };
    let email = payload.email.trim();
    if email.is_empty() || payload.password.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "email and password are required");
    }
    if !state.schema.has_table("v2_user")
        || !state.schema.has_column("v2_user", "id")
        || !state.schema.has_column("v2_user", "email")
        || !state.schema.has_column("v2_user", "password")
        || !state.schema.has_column("v2_user", "is_admin")
        || !state.schema.has_column("v2_user", "banned")
    {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "admin_schema_incompatible");
    }
    let password_algo = if state.schema.has_column("v2_user", "password_algo") {
        "CAST(password_algo AS CHAR) AS password_algo"
    } else {
        "NULL AS password_algo"
    };
    let password_salt = if state.schema.has_column("v2_user", "password_salt") {
        "CAST(password_salt AS CHAR) AS password_salt"
    } else {
        "NULL AS password_salt"
    };
    let sql = format!(
        "SELECT id, email, password, {password_algo}, {password_salt}, \
         CAST(is_admin AS SIGNED) AS is_admin, CAST(banned AS SIGNED) AS banned \
         FROM v2_user WHERE email = ? LIMIT 1"
    );
    let row = match sqlx::query(&sql).bind(email).fetch_optional(pool).await {
        Ok(row) => row,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "admin lookup failed"),
    };

    let Some(row) = row else {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "invalid administrator credentials",
        );
    };
    let user_id = row.try_get::<i64, _>("id").unwrap_or_default();
    let stored_email = row
        .try_get::<String, _>("email")
        .unwrap_or_else(|_| email.to_owned());
    let stored_hash = row.try_get::<String, _>("password").unwrap_or_default();
    let algorithm = row
        .try_get::<Option<String>, _>("password_algo")
        .unwrap_or_default();
    let salt = row
        .try_get::<Option<String>, _>("password_salt")
        .unwrap_or_default();
    let is_admin = row.try_get::<i64, _>("is_admin").unwrap_or_default() != 0;
    let banned = row.try_get::<i64, _>("banned").unwrap_or_default() != 0;
    if banned
        || !is_admin
        || !php_compatible_password_verify(
            algorithm.as_deref(),
            salt.as_deref(),
            &payload.password,
            &stored_hash,
        )
    {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "invalid administrator credentials",
        );
    }

    let token = Uuid::new_v4().to_string();
    let expires_at = now_unix() + SESSION_TTL_SECONDS;
    let mut sessions = state.sessions.write().await;
    if sessions.len() >= 1024
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, session)| session.expires_at)
            .map(|(token, _)| token.clone())
    {
        sessions.remove(&oldest);
    }
    sessions.insert(
        token.clone(),
        Session {
            user_id,
            email: stored_email,
            is_admin: true,
            expires_at,
            single_use: false,
        },
    );

    Json(LoginResponse {
        token,
        expires_at,
        user_id,
        is_admin: true,
        read_only: read_only(&state),
    })
    .into_response()
}

async fn passport_login(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let email = payload.email.trim();
    if email.is_empty() || payload.password.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "email and password are required");
    }
    if !state.schema.has_table("v2_user")
        || !state.schema.has_column("v2_user", "id")
        || !state.schema.has_column("v2_user", "email")
        || !state.schema.has_column("v2_user", "password")
        || !state.schema.has_column("v2_user", "is_admin")
        || !state.schema.has_column("v2_user", "banned")
    {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "user_schema_incompatible");
    }
    let password_algo = if state.schema.has_column("v2_user", "password_algo") {
        "CAST(password_algo AS CHAR) AS password_algo"
    } else {
        "NULL AS password_algo"
    };
    let password_salt = if state.schema.has_column("v2_user", "password_salt") {
        "CAST(password_salt AS CHAR) AS password_salt"
    } else {
        "NULL AS password_salt"
    };
    let subscription_token = if state.schema.has_column("v2_user", "token") {
        "CAST(token AS CHAR) AS user_token"
    } else {
        "NULL AS user_token"
    };
    let sql = format!(
        "SELECT id, email, password, {password_algo}, {password_salt}, {subscription_token}, \
         CAST(is_admin AS SIGNED) AS is_admin, CAST(banned AS SIGNED) AS banned \
         FROM v2_user WHERE email = ? LIMIT 1"
    );
    let row = match sqlx::query(&sql).bind(email).fetch_optional(pool).await {
        Ok(row) => row,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "user_lookup_failed"),
    };
    let Some(row) = row else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid credentials");
    };
    let user_id = row.try_get::<i64, _>("id").unwrap_or_default();
    let stored_email = row
        .try_get::<String, _>("email")
        .unwrap_or_else(|_| email.to_owned());
    let stored_hash = row.try_get::<String, _>("password").unwrap_or_default();
    let algorithm = row
        .try_get::<Option<String>, _>("password_algo")
        .unwrap_or_default();
    let salt = row
        .try_get::<Option<String>, _>("password_salt")
        .unwrap_or_default();
    let is_admin = row.try_get::<i64, _>("is_admin").unwrap_or_default() != 0;
    let banned = row.try_get::<i64, _>("banned").unwrap_or_default() != 0;
    if banned
        || !php_compatible_password_verify(
            algorithm.as_deref(),
            salt.as_deref(),
            &payload.password,
            &stored_hash,
        )
    {
        return api_error(StatusCode::UNAUTHORIZED, "invalid credentials");
    }
    let subscription_token = row
        .try_get::<Option<String>, _>("user_token")
        .unwrap_or_default();
    let (session_token, expires_at) = issue_session(&state, user_id, stored_email, is_admin).await;
    let mut data = xboard_auth_data(&session_token, subscription_token, is_admin);
    data["expires_at"] = json!(expires_at);
    xboard_success(data)
}

fn safe_redirect_target(value: Option<&str>) -> String {
    let value = value.map(str::trim).filter(|value| !value.is_empty());
    let Some(value) = value else {
        return "dashboard".to_owned();
    };
    if value.len() > 512
        || value.chars().any(char::is_control)
        || value.starts_with("//")
        || value.contains("://")
    {
        return "dashboard".to_owned();
    }
    value.trim_start_matches('/').to_owned()
}

fn form_url_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn issue_quick_login_token(state: &AppState, session: &Session) -> String {
    let token = format!("quick:{}", Uuid::new_v4().simple());
    let mut sessions = state.sessions.write().await;
    sessions.retain(|_, value| value.expires_at > now_unix());
    if sessions.len() >= 1024
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, value)| value.expires_at)
            .map(|(token, _)| token.clone())
    {
        sessions.remove(&oldest);
    }
    sessions.insert(
        token.clone(),
        Session {
            user_id: session.user_id,
            email: session.email.clone(),
            is_admin: session.is_admin,
            // Mail-link and quick-login tokens are deliberately short-lived.
            expires_at: now_unix() + 5 * 60,
            single_use: true,
        },
    );
    token
}

async fn quick_login_url(state: &AppState, session: &Session, redirect: Option<&str>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let settings = database_settings(pool, &state.schema).await;
    let app_url = settings
        .get("app_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("")
        .trim_end_matches('/');
    let target = safe_redirect_target(redirect);
    let verify = issue_quick_login_token(state, session).await;
    let path = format!(
        "/#/login?verify={}&redirect={}",
        form_url_component(&verify),
        form_url_component(&target)
    );
    let url = if app_url.is_empty() {
        path
    } else {
        format!("{app_url}{path}")
    };
    xboard_success(json!(url))
}

async fn passport_get_quick_login_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<QuickLoginRequest>,
) -> Response {
    let token = payload
        .auth_data
        .as_deref()
        .and_then(|value| value.strip_prefix("Bearer ").or(Some(value)))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| bearer_token(&headers));
    let Some(token) = token else {
        return xboard_failure(StatusCode::UNAUTHORIZED, "missing bearer token");
    };
    let Some(session) = session_for_token(&state, &token).await else {
        return xboard_failure(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    if session.single_use {
        return xboard_failure(StatusCode::UNAUTHORIZED, "invalid or expired session");
    }
    quick_login_url(&state, &session, payload.redirect.as_deref()).await
}

async fn user_get_quick_login_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<QuickLoginRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    quick_login_url(&state, &session, payload.redirect.as_deref()).await
}

async fn passport_login_with_mail_link(
    State(state): State<AppState>,
    Json(payload): Json<MailLinkRequest>,
) -> Response {
    if !payload.email.contains('@') || payload.email.chars().any(char::is_control) {
        return xboard_failure(StatusCode::BAD_REQUEST, "email_invalid");
    }
    // Sending a mail is an external side effect.  7Board deliberately does
    // not pretend that a queue or SMTP provider exists; an operator must
    // configure one before this route can claim XBoard's success response.
    let _ = (state, payload.redirect);
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "email_delivery_not_configured")
}

async fn passport_send_email_verify(
    State(state): State<AppState>,
    Json(payload): Json<MailLinkRequest>,
) -> Response {
    if !payload.email.contains('@') || payload.email.chars().any(char::is_control) {
        return xboard_failure(StatusCode::BAD_REQUEST, "email_invalid");
    }
    let _ = state;
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "email_delivery_not_configured")
}

async fn passport_comm_pv(
    State(state): State<AppState>,
    Json(payload): Json<CommPvRequest>,
) -> Response {
    let Some(code) = payload
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return xboard_success(json!(true));
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_invite_code")
        || !state.schema.has_column("v2_invite_code", "code")
        || !state.schema.has_column("v2_invite_code", "pv")
    {
        return xboard_failure(StatusCode::CONFLICT, "invite_schema_incompatible");
    }
    match sqlx::query("UPDATE v2_invite_code SET pv = COALESCE(pv, 0) + 1 WHERE code = ?")
        .bind(code)
        .execute(pool)
        .await
    {
        Ok(_) => xboard_success(json!(true)),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "invite_pv_update_failed"),
    }
}

async fn passport_token2_login(
    State(state): State<AppState>,
    Query(query): Query<TokenLoginQuery>,
) -> Response {
    if let Some(verify) = query
        .verify
        .as_deref()
        .map(str::trim)
        .filter(|value| value.starts_with("quick:"))
    {
        let Some(session) = session_for_token(&state, verify).await else {
            return xboard_failure(StatusCode::UNAUTHORIZED, "token_invalid");
        };
        // A quick-login link is single-use.  It is removed only after the
        // short-lived session has been validated, so a malformed request does
        // not consume a valid link.
        state.sessions.write().await.remove(verify);
        let subscription_token = if let Some(pool) = state.db.as_ref()
            && state.schema.has_column("v2_user", "token")
        {
            sqlx::query(
                "SELECT CAST(token AS CHAR) AS user_token FROM v2_user WHERE id = ? LIMIT 1",
            )
            .bind(session.user_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .and_then(|row| row_string(&row, "user_token"))
        } else {
            None
        };
        let (session_token, expires_at) =
            issue_session(&state, session.user_id, session.email, session.is_admin).await;
        let mut data = xboard_auth_data(&session_token, subscription_token, session.is_admin);
        data["expires_at"] = json!(expires_at);
        return xboard_success(data);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let token = query
        .token
        .or(query.verify)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let Some(token) = token else {
        return xboard_failure(StatusCode::BAD_REQUEST, "invalid token");
    };
    if !state.schema.has_table("v2_user") || !state.schema.has_column("v2_user", "token") {
        return xboard_failure(StatusCode::CONFLICT, "user_schema_incompatible");
    }
    let sql = format!(
        "{} WHERE token = ? LIMIT 1",
        user_projection_sql(&state.schema)
    );
    let row = match sqlx::query(&sql).bind(token).fetch_optional(pool).await {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::UNAUTHORIZED, "token_invalid"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_lookup_failed"),
    };
    if row_i64(&row, "user_banned").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::FORBIDDEN, "user_banned");
    }
    let user_id = row_i64(&row, "id").unwrap_or_default();
    let email = row_string(&row, "user_email").unwrap_or_default();
    let subscription_token = row_string(&row, "user_token");
    let (session_token, expires_at) = issue_session(&state, user_id, email, false).await;
    let mut data = xboard_auth_data(&session_token, subscription_token, false);
    data["expires_at"] = json!(expires_at);
    xboard_success(data)
}

async fn passport_forget(
    State(state): State<AppState>,
    Json(payload): Json<PasswordResetRequest>,
) -> Response {
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !(8..=128).contains(&payload.password.len()) {
        return xboard_failure(StatusCode::BAD_REQUEST, "password_length_invalid");
    }
    let hash = match bcrypt::hash(&payload.password, bcrypt::DEFAULT_COST) {
        Ok(hash) => hash,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "password_hash_failed"),
    };
    let Some(row) = (match sqlx::query("SELECT id FROM v2_user WHERE email = ? LIMIT 1")
        .bind(payload.email.trim())
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_lookup_failed"),
    }) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "user_not_found");
    };
    let id = row_i64(&row, "id").unwrap_or_default();
    let mut assignments = vec!["`password` = ?".to_owned()];
    if state.schema.has_column("v2_user", "password_algo") {
        assignments.push("`password_algo` = NULL".to_owned());
    }
    if state.schema.has_column("v2_user", "password_salt") {
        assignments.push("`password_salt` = NULL".to_owned());
    }
    if state.schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    if sqlx::query(&sql)
        .bind(hash)
        .bind(id)
        .execute(pool)
        .await
        .is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "password_reset_failed");
    }
    let _ = payload.email_code;
    xboard_success(json!(true))
}

async fn guest_comm_config(State(state): State<AppState>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let settings = database_settings(pool, &state.schema).await;
    let bool_setting = |key: &str, default: bool| {
        setting_bool_value(
            setting_value(&settings, key).and_then(Value::as_str),
            setting_value(&settings, key)
                .and_then(Value::as_i64)
                .map(|value| value != 0)
                .unwrap_or(default),
        )
    };
    xboard_success(json!({
        "tos_url": setting_value(&settings, "tos_url").cloned().unwrap_or(Value::Null),
        "is_email_verify": bool_setting("email_verify", false),
        "is_invite_force": bool_setting("invite_force", false),
        "email_whitelist_suffix": setting_value(&settings, "email_whitelist_suffix").cloned().unwrap_or(Value::Null),
        "is_captcha": bool_setting("captcha_enable", false),
        "captcha_type": setting_value(&settings, "captcha_type").cloned().unwrap_or_else(|| json!("recaptcha")),
        "recaptcha_site_key": setting_value(&settings, "recaptcha_site_key").cloned().unwrap_or(Value::Null),
        "recaptcha_v3_site_key": setting_value(&settings, "recaptcha_v3_site_key").cloned().unwrap_or(Value::Null),
        "recaptcha_v3_score_threshold": setting_value(&settings, "recaptcha_v3_score_threshold").cloned().unwrap_or_else(|| json!(0.5)),
        "turnstile_site_key": setting_value(&settings, "turnstile_site_key").cloned().unwrap_or(Value::Null),
        "app_description": setting_value(&settings, "app_description").cloned().unwrap_or_else(|| json!("")),
        "app_url": setting_value(&settings, "app_url").cloned().unwrap_or_else(|| json!("")),
        "logo": setting_value(&settings, "logo").cloned().unwrap_or(Value::Null),
        "is_recaptcha": bool_setting("captcha_enable", false)
    }))
}

async fn client_app_config(State(state): State<AppState>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let settings = database_settings(pool, &state.schema).await;
    let get = |key: &str, default: Value| setting_value(&settings, key).cloned().unwrap_or(default);
    let config = json!({
        "app_info": {
            "app_name": get("app_name", json!("7Board")),
            "app_description": get("app_description", json!("")),
            "app_url": get("app_url", json!("")),
            "logo": get("logo", Value::Null),
            "version": get("app_version", json!(BUILD_ID))
        },
        "features": {
            "enable_register": !setting_bool_value(setting_value(&settings, "stop_register").and_then(Value::as_str), false),
            "enable_invite_system": true,
            "enable_ticket_system": state.schema.has_table("v2_ticket"),
            "enable_commission_system": state.schema.has_column("v2_user", "commission_balance"),
            "enable_traffic_log": state.schema.has_table("v2_stat_user"),
            "enable_knowledge_base": state.schema.has_table("v2_knowledge"),
            "enable_announcements": state.schema.has_table("v2_notice"),
            "enable_coupon_system": state.schema.has_table("v2_coupon")
        },
        "security_config": {
            "is_email_verify": setting_bool_value(setting_value(&settings, "email_verify").and_then(Value::as_str), false),
            "is_invite_force": setting_bool_value(setting_value(&settings, "invite_force").and_then(Value::as_str), false)
        },
        "last_updated": now_unix()
    });
    let mut config = config;
    let hash = hex_digest(config.to_string().as_bytes());
    config["config_hash"] = json!(hash);
    (StatusCode::OK, Json(json!({"data": config}))).into_response()
}

async fn client_app_version(State(state): State<AppState>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let settings = database_settings(pool, &state.schema).await;
    xboard_success(json!({
        "windows_version": setting_value(&settings, "windows_version").cloned().unwrap_or(Value::Null),
        "windows_download_url": setting_value(&settings, "windows_download_url").cloned().unwrap_or(Value::Null),
        "macos_version": setting_value(&settings, "macos_version").cloned().unwrap_or(Value::Null),
        "macos_download_url": setting_value(&settings, "macos_download_url").cloned().unwrap_or(Value::Null),
        "android_version": setting_value(&settings, "android_version").cloned().unwrap_or(Value::Null),
        "android_download_url": setting_value(&settings, "android_download_url").cloned().unwrap_or(Value::Null)
    }))
}

fn php_urldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = (bytes[index + 1] as char).to_digit(16);
                let low = (bytes[index + 2] as char).to_digit(16);
                if let (Some(high), Some(low)) = (high, low) {
                    decoded.push(((high << 4) | low) as u8);
                    index += 3;
                } else {
                    decoded.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn php_sorted_query(params: &BTreeMap<String, String>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, value);
    }
    php_urldecode(&serializer.finish())
}

fn md5_hex(value: &str) -> String {
    let mut digest = Md5::new();
    digest.update(value.as_bytes());
    format!("{:x}", digest.finalize())
}

fn epay_signature(params: &BTreeMap<String, String>, key: &str) -> String {
    md5_hex(&format!("{}{}", php_sorted_query(params), key))
}

fn decimal_amount_cents(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let amount = value.parse::<f64>().ok()?;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    Some((amount * 100.0).round() as i64)
}

fn epay_config(row: &MySqlRow) -> Option<serde_json::Map<String, Value>> {
    let raw = row_string(row, "payment_config")?;
    serde_json::from_str::<Value>(&raw)
        .ok()?
        .as_object()
        .cloned()
}

fn epay_payment_url(
    config: &serde_json::Map<String, Value>,
    uuid: &str,
    trade_no: &str,
    total_amount: i64,
) -> Option<String> {
    let gateway = config
        .get("url")
        .and_then(Value::as_str)?
        .trim()
        .trim_end_matches('/');
    let pid = config.get("pid").and_then(Value::as_str)?.trim();
    let key = config.get("key").and_then(Value::as_str)?.trim();
    if gateway.is_empty() || pid.is_empty() || key.is_empty() {
        return None;
    }
    let base = public_base_url()?;
    let notify_domain = config
        .get("notify_domain")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&base);
    let notify_url = format!(
        "{}/api/v1/guest/payment/notify/EPay/{}",
        notify_domain.trim_end_matches('/'),
        url_component(uuid)
    );
    let return_url = format!(
        "{}/#/order/{}",
        base.trim_end_matches('/'),
        url_component(trade_no)
    );
    let mut params = BTreeMap::from([
        (
            "money".to_owned(),
            format!("{:.2}", total_amount as f64 / 100.0),
        ),
        ("name".to_owned(), trade_no.to_owned()),
        ("notify_url".to_owned(), notify_url),
        ("out_trade_no".to_owned(), trade_no.to_owned()),
        ("pid".to_owned(), pid.to_owned()),
        ("return_url".to_owned(), return_url),
    ]);
    if let Some(payment_type) = config
        .get("type")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        params.insert("type".to_owned(), payment_type.trim().to_owned());
    }
    let signature = epay_signature(&params, key);
    params.insert("sign".to_owned(), signature);
    params.insert("sign_type".to_owned(), "MD5".to_owned());
    let query = params
        .iter()
        .map(|(name, value)| format!("{}={}", url_component(name), url_component(value)))
        .collect::<Vec<_>>()
        .join("&");
    Some(format!("{gateway}/submit.php?{query}"))
}

async fn guest_payment_notify(
    State(state): State<AppState>,
    Path((method, uuid)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_payment")
        || !state.schema.has_column("v2_payment", "uuid")
        || !state.schema.has_column("v2_payment", "config")
    {
        return xboard_failure(StatusCode::CONFLICT, "payment_schema_incompatible");
    }
    let mut params = query;
    if !body.is_empty() {
        for (key, value) in url::form_urlencoded::parse(&body) {
            params.insert(key.into_owned(), value.into_owned());
        }
    }
    let Some(sign) = params
        .get("sign")
        .cloned()
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_signature_missing");
    };
    let row = match sqlx::query(
        "SELECT id, uuid, payment, enable, config AS payment_config FROM v2_payment WHERE uuid = ? LIMIT 1",
    )
    .bind(uuid)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "payment_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_query_failed"),
    };
    if row_i64(&row, "enable").unwrap_or_default() == 0
        || !row_string(&row, "payment").is_some_and(|value| value.eq_ignore_ascii_case(&method))
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_method_unavailable");
    }
    let Some(config) = epay_config(&row) else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "payment_config_invalid");
    };
    let Some(key) = config
        .get("key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "payment_config_invalid");
    };
    let signed = params
        .iter()
        .filter(|(name, _)| name.as_str() != "sign" && name.as_str() != "sign_type")
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    if epay_signature(&signed, key) != sign {
        return xboard_failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "payment_signature_invalid",
        );
    }
    if params
        .get("trade_status")
        .is_some_and(|status| status != "TRADE_SUCCESS")
    {
        return xboard_failure(StatusCode::UNPROCESSABLE_ENTITY, "payment_not_success");
    }
    let Some(trade_no) = params
        .get("out_trade_no")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_trade_missing");
    };
    let Some(callback_no) = params
        .get("trade_no")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_callback_missing");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_begin_failed"),
    };
    let Some(order) = (match sqlx::query(
        "SELECT id, total_amount, status FROM v2_order WHERE trade_no = ? LIMIT 1 FOR UPDATE",
    )
    .bind(trade_no)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payment_order_query_failed",
            );
        }
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "order_not_found");
    };
    if let Some(money) = params.get("money")
        && decimal_amount_cents(money) != row_i64(&order, "total_amount")
    {
        return xboard_failure(StatusCode::UNPROCESSABLE_ENTITY, "payment_amount_mismatch");
    }
    if row_i64(&order, "status").unwrap_or_default() != 0 {
        return (StatusCode::OK, "success").into_response();
    }
    let order_id = row_i64(&order, "id").unwrap_or_default();
    let mut assignments = vec!["status = 1".to_owned()];
    if state.schema.has_column("v2_order", "paid_at") {
        assignments.push("paid_at = UNIX_TIMESTAMP()".to_owned());
    }
    if state.schema.has_column("v2_order", "callback_no") {
        assignments.push("callback_no = ?".to_owned());
    }
    let sql = format!(
        "UPDATE v2_order SET {} WHERE id = ? AND status = 0",
        assignments.join(", ")
    );
    let mut update = sqlx::query(&sql);
    if state.schema.has_column("v2_order", "callback_no") {
        update = update.bind(callback_no);
    }
    let updated = match update.bind(order_id).execute(&mut *tx).await {
        Ok(result) => result.rows_affected() == 1,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payment_order_update_failed",
            );
        }
    };
    if !updated {
        return (StatusCode::OK, "success").into_response();
    }
    if let Err(message) = activate_order_tx(&mut tx, &state, order_id).await {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, message);
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_commit_failed");
    }
    (StatusCode::OK, "success").into_response()
}

async fn passport_register(
    State(state): State<AppState>,
    Json(payload): Json<RegisterRequest>,
) -> Response {
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let email = payload.email.trim();
    if email.len() > 64 || !email.contains('@') || email.chars().any(char::is_control) {
        return api_error(StatusCode::BAD_REQUEST, "invalid_email");
    }
    if !(8..=128).contains(&payload.password.len()) {
        return api_error(StatusCode::BAD_REQUEST, "password_length_invalid");
    }
    let required = [
        "email",
        "password",
        "password_algo",
        "balance",
        "commission_balance",
        "commission_type",
        "t",
        "u",
        "d",
        "transfer_enable",
        "banned",
        "is_admin",
        "uuid",
        "token",
        "created_at",
        "updated_at",
    ];
    if required
        .iter()
        .any(|column| !state.schema.has_column("v2_user", column))
    {
        return api_error(StatusCode::CONFLICT, "registration_schema_incompatible");
    }
    let invite_force = setting_bool_value(
        database_setting(pool, &state.schema, "invite_force")
            .await
            .as_deref(),
        parse_bool_env("SEVENBOARD_INVITE_FORCE"),
    );
    let invite_never_expire = setting_bool_value(
        database_setting(pool, &state.schema, "invite_never_expire")
            .await
            .as_deref(),
        parse_bool_env("SEVENBOARD_INVITE_NEVER_EXPIRE"),
    );
    let invite_code = payload
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if invite_force && invite_code.is_none() {
        return xboard_failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invitation code is required",
        );
    }
    let password = match bcrypt::hash(&payload.password, bcrypt::DEFAULT_COST) {
        Ok(password) => password,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "password_hash_failed"),
    };
    let uuid = Uuid::new_v4().to_string();
    let token = Uuid::new_v4().simple().to_string();
    let now = now_unix() as i64;
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "registration_failed"),
    };
    let exists = sqlx::query("SELECT id FROM v2_user WHERE email = ? LIMIT 1 FOR UPDATE")
        .bind(email)
        .fetch_optional(&mut *tx)
        .await;
    match exists {
        Ok(Some(_)) => return xboard_failure(StatusCode::CONFLICT, "email_already_registered"),
        Ok(None) => {}
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "registration_lookup_failed",
            );
        }
    }
    let invite_user_id = if let Some(code) = invite_code {
        if !state.schema.has_table("v2_invite_code")
            || !state.schema.has_column("v2_invite_code", "code")
            || !state.schema.has_column("v2_invite_code", "user_id")
            || !state.schema.has_column("v2_invite_code", "status")
        {
            if invite_force {
                return xboard_failure(StatusCode::CONFLICT, "invitation_schema_incompatible");
            }
            None
        } else {
            let row = sqlx::query(
                "SELECT id, user_id FROM v2_invite_code WHERE code = ? AND status = 0 LIMIT 1 FOR UPDATE",
            )
            .bind(code)
            .fetch_optional(&mut *tx)
            .await;
            match row {
                Ok(Some(row)) => Some((
                    row_i64(&row, "id").unwrap_or_default(),
                    row_i64(&row, "user_id").unwrap_or_default(),
                )),
                Ok(None) if invite_force => {
                    return xboard_failure(StatusCode::BAD_REQUEST, "invalid invitation code");
                }
                Ok(None) => None,
                Err(_) => {
                    return api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "invitation_lookup_failed",
                    );
                }
            }
        }
    } else {
        None
    };
    let include_inviter =
        invite_user_id.is_some() && state.schema.has_column("v2_user", "invite_user_id");
    if invite_user_id.is_some() && !include_inviter && invite_force {
        return xboard_failure(StatusCode::CONFLICT, "registration_schema_incompatible");
    }
    let sql = if include_inviter {
        "INSERT INTO v2_user (email, password, password_algo, invite_user_id, balance, commission_balance, commission_type, t, u, d, transfer_enable, banned, is_admin, uuid, token, created_at, updated_at) VALUES (?, ?, NULL, ?, 0, 0, 0, 0, 0, 0, 0, 0, 0, ?, ?, ?, ?)"
    } else {
        "INSERT INTO v2_user (email, password, password_algo, balance, commission_balance, commission_type, t, u, d, transfer_enable, banned, is_admin, uuid, token, created_at, updated_at) VALUES (?, ?, NULL, 0, 0, 0, 0, 0, 0, 0, 0, 0, ?, ?, ?, ?)"
    };
    let mut insert = sqlx::query(sql).bind(email).bind(password);
    if let Some((_, inviter_id)) = invite_user_id
        && include_inviter
    {
        insert = insert.bind(inviter_id);
    }
    let result = match insert
        .bind(uuid)
        .bind(token.clone())
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await
    {
        Ok(result) => result,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "registration_failed"),
    };
    let user_id = result.last_insert_id() as i64;
    if let Some((invite_id, _)) = invite_user_id
        && state.schema.has_column("v2_invite_code", "status")
        && !invite_never_expire
        && sqlx::query(
            "UPDATE v2_invite_code SET status = 1, updated_at = ? WHERE id = ? AND status = 0",
        )
        .bind(now)
        .bind(invite_id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invitation_update_failed",
        );
    }
    if tx.commit().await.is_err() {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "registration_commit_failed",
        );
    }
    let (session_token, expires_at) = issue_session(&state, user_id, email.to_owned(), false).await;
    let mut data = xboard_auth_data(&session_token, Some(token), false);
    data["expires_at"] = json!(expires_at);
    xboard_success(data)
}

async fn admin_me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Ok(session) = require_session(&headers, &state).await else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    Json(MeResponse {
        user_id: session.user_id,
        email: session.email,
        is_admin: true,
        read_only: read_only(&state),
        database_site: state.db_site.to_string(),
    })
    .into_response()
}

async fn guest_plans(State(state): State<AppState>) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match fetch_plans(pool, &state.schema, true).await {
        Ok(plans) => xboard_success(json!(plans)),
        Err(_) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "plan_query_failed"),
    }
}

async fn user_check_login(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    xboard_success(json!({
        "is_login": true,
        "is_admin": session.is_admin,
        "user_id": session.user_id
    }))
}

async fn user_reset_security(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_user", "uuid") || !state.schema.has_column("v2_user", "token") {
        return xboard_failure(StatusCode::CONFLICT, "security_schema_incompatible");
    }
    let uuid = Uuid::new_v4().to_string();
    let token = Uuid::new_v4().simple().to_string();
    let updated = if state.schema.has_column("v2_user", "updated_at") {
        sqlx::query(&format!(
            "UPDATE v2_user SET uuid = ?, token = ?, {UPDATED_AT_ASSIGNMENT_SQL} WHERE id = ?"
        ))
        .bind(uuid)
        .bind(&token)
        .bind(session.user_id)
        .execute(pool)
        .await
    } else {
        sqlx::query("UPDATE v2_user SET uuid = ?, token = ? WHERE id = ?")
            .bind(uuid)
            .bind(&token)
            .bind(session.user_id)
            .execute(pool)
            .await
    };
    if updated.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "security_reset_failed");
    }
    xboard_success(json!(subscription_url(&token)))
}

async fn user_change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<PasswordChangeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !(8..=128).contains(&payload.new_password.len()) {
        return xboard_failure(StatusCode::BAD_REQUEST, "password_length_invalid");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let Some(row) = (match sqlx::query(&format!(
        "{} WHERE id = ? LIMIT 1",
        user_projection_sql(&state.schema)
    ))
    .bind(session.user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_lookup_failed"),
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "user_not_found");
    };
    if !php_compatible_password_verify(
        row_string(&row, "user_password_algo").as_deref(),
        row_string(&row, "user_password_salt").as_deref(),
        &payload.old_password,
        &row_string(&row, "user_password").unwrap_or_default(),
    ) {
        return xboard_failure(StatusCode::BAD_REQUEST, "old_password_incorrect");
    }
    let hash = match bcrypt::hash(&payload.new_password, bcrypt::DEFAULT_COST) {
        Ok(hash) => hash,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "password_hash_failed"),
    };
    let mut assignments = vec!["`password` = ?".to_owned()];
    if state.schema.has_column("v2_user", "password_algo") {
        assignments.push("`password_algo` = NULL".to_owned());
    }
    if state.schema.has_column("v2_user", "password_salt") {
        assignments.push("`password_salt` = NULL".to_owned());
    }
    if state.schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    if sqlx::query(&sql)
        .bind(hash)
        .bind(session.user_id)
        .execute(pool)
        .await
        .is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "password_update_failed");
    }
    let current = bearer_token(&headers);
    let mut sessions = state.sessions.write().await;
    sessions
        .retain(|token, item| item.user_id != session.user_id || current.as_deref() == Some(token));
    xboard_success(json!(true))
}

async fn user_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<UserPreferenceRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut assignments = Vec::new();
    let mut binds = Vec::new();
    if let Some(value) = payload.remind_expire {
        if !state.schema.has_column("v2_user", "remind_expire") {
            return xboard_failure(StatusCode::CONFLICT, "schema_missing_remind_expire");
        }
        assignments.push("`remind_expire` = ?");
        binds.push(if value { 1_i64 } else { 0_i64 });
    }
    if let Some(value) = payload.remind_traffic {
        if !state.schema.has_column("v2_user", "remind_traffic") {
            return xboard_failure(StatusCode::CONFLICT, "schema_missing_remind_traffic");
        }
        assignments.push("`remind_traffic` = ?");
        binds.push(if value { 1_i64 } else { 0_i64 });
    }
    if assignments.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "empty_user_update");
    }
    if state.schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL);
    }
    let sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    let mut query = sqlx::query(&sql);
    for value in binds {
        query = query.bind(value);
    }
    if query.bind(session.user_id).execute(pool).await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_update_failed");
    }
    xboard_success(json!(true))
}

async fn user_stat(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let pending = if state.schema.has_table("v2_order") {
        sqlx::query("SELECT COUNT(*) AS count FROM v2_order WHERE user_id = ? AND status = 0")
            .bind(session.user_id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
    } else {
        0
    };
    let tickets = if state.schema.has_table("v2_ticket") {
        sqlx::query("SELECT COUNT(*) AS count FROM v2_ticket WHERE user_id = ? AND status = 0")
            .bind(session.user_id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
    } else {
        0
    };
    let invitees = if state.schema.has_column("v2_user", "invite_user_id") {
        sqlx::query("SELECT COUNT(*) AS count FROM v2_user WHERE invite_user_id = ?")
            .bind(session.user_id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
    } else {
        0
    };
    xboard_success(json!([pending, tickets, invitees]))
}

async fn user_transfer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TransferRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if payload.transfer_amount <= 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "invalid_transfer_amount");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_user", "commission_balance")
        || !state.schema.has_column("v2_user", "balance")
    {
        return xboard_failure(StatusCode::CONFLICT, "commission_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "transfer_failed"),
    };
    let row = match sqlx::query(
        "SELECT commission_balance, balance FROM v2_user WHERE id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "transfer_failed"),
    };
    let commission = row_i64(&row, "commission_balance").unwrap_or_default();
    if payload.transfer_amount > commission {
        return xboard_failure(StatusCode::BAD_REQUEST, "insufficient_commission_balance");
    }
    let updated = sqlx::query(&format!(
        "UPDATE v2_user SET commission_balance = commission_balance - ?, balance = balance + ?{} WHERE id = ?",
        if state.schema.has_column("v2_user", "updated_at") { format!(", {UPDATED_AT_ASSIGNMENT_SQL}") } else { String::new() }
    ))
    .bind(payload.transfer_amount)
    .bind(payload.transfer_amount)
    .bind(session.user_id)
    .execute(&mut *tx)
    .await;
    if updated.is_err() || tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "transfer_failed");
    }
    xboard_success(json!(true))
}

async fn user_active_sessions(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let sessions = state.sessions.read().await;
    let data = sessions
        .iter()
        .filter(|(_, item)| item.user_id == session.user_id && item.expires_at > now_unix())
        .map(|(token, item)| {
            json!({
                "id": hex_digest(token.as_bytes())[..16].to_owned(),
                "created_at": item.expires_at.saturating_sub(SESSION_TTL_SECONDS),
                "expires_at": item.expires_at,
                "current": bearer_token(&headers).as_deref() == Some(token.as_str())
            })
        })
        .collect::<Vec<_>>();
    xboard_success(json!(data))
}

async fn user_remove_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<SessionRemoveRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let mut sessions = state.sessions.write().await;
    let target = sessions
        .iter()
        .find(|(token, item)| {
            item.user_id == session.user_id
                && hex_digest(token.as_bytes()).starts_with(&payload.session_id)
        })
        .map(|(token, _)| token.clone());
    if let Some(target) = target {
        sessions.remove(&target);
    }
    xboard_success(json!(true))
}

async fn user_info(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let row = match read_user_row(pool, &state.schema, session.user_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    };
    xboard_success(user_json(&row, true))
}

async fn user_subscribe(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let row = match read_user_row(pool, &state.schema, session.user_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    };
    let mut data = user_json(&row, true);
    if let Some(plan_id) = row_i64(&row, "user_plan_id")
        && let Ok(plans) = fetch_plans(pool, &state.schema, false).await
        && let Some(plan) = plans
            .into_iter()
            .find(|plan| plan["id"].as_i64() == Some(plan_id))
    {
        data["plan"] = plan;
    }
    xboard_success(data)
}

async fn user_plans(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    guest_plans(State(state)).await
}

async fn user_servers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let row = match read_user_row(pool, &state.schema, session.user_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    };
    let group_id = row_i64(&row, "user_group_id");
    let nodes = match subscription_nodes(pool, &state.schema, group_id).await {
        Ok(nodes) => nodes,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "server_query_failed"),
    };
    let data = nodes
        .iter()
        .map(|node| {
            json!({
                "id": node.fields.id,
                "name": node.name,
                "type": node.fields.node_type,
                "host": node.host,
                "port": node.fields.server_port,
                "enabled": node.fields.enabled,
            })
        })
        .collect::<Vec<_>>();
    xboard_success(json!(data))
}

async fn user_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let table = "v2_order";
    if !state.schema.has_table(table) || !state.schema.has_column(table, "user_id") {
        return api_error(StatusCode::CONFLICT, "schema_missing_v2_order");
    }
    let fields: &[(&str, &str)] = &[
        ("trade_no", "trade_no"),
        ("plan_id", "plan_id"),
        ("period", "period"),
        ("total_amount", "total_amount"),
        ("discount_amount", "discount_amount"),
        ("surplus_amount", "surplus_amount"),
        ("balance_amount", "balance_amount"),
        ("status", "status"),
        ("paid_at", "paid_at"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    let mut select = String::from("SELECT id");
    for (alias, column) in fields {
        if state.schema.has_column(table, column) {
            select.push_str(&format!(", CAST(`{column}` AS CHAR) AS `{alias}`"));
        } else {
            select.push_str(&format!(", NULL AS `{alias}`"));
        }
    }
    let cursor = query.cursor.unwrap_or(0);
    let limit = query.limit.unwrap_or(100).clamp(1, 500) as i64;
    let sql =
        format!("{select} FROM v2_order WHERE user_id = ? AND id > ? ORDER BY id ASC LIMIT ?");
    let rows = match sqlx::query(&sql)
        .bind(session.user_id)
        .bind(cursor)
        .bind(limit)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    };
    let items = rows
        .iter()
        .map(|row| {
            let mut item = serde_json::Map::new();
            item.insert(
                "id".to_owned(),
                json!(row_i64(row, "id").unwrap_or_default()),
            );
            for (alias, _) in fields {
                item.insert((*alias).to_owned(), json_number_or_string(row, alias));
            }
            Value::Object(item)
        })
        .collect::<Vec<_>>();
    let next_cursor = if items.len() == limit as usize {
        items.last().and_then(|item| item["id"].as_i64())
    } else {
        None
    };
    xboard_success(json!({
        "items": items,
        "count": items.len(),
        "next_cursor": next_cursor
    }))
}

fn value_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value.round() as i64)),
        Value::String(value) => value
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| value.parse::<f64>().ok().map(|value| value.round() as i64)),
        _ => None,
    }
}

fn plan_price_cents_value(plan: &Value, period: &str) -> Option<i64> {
    let field = match period_alias(period).as_str() {
        "monthly" => "month_price",
        "quarterly" => "quarter_price",
        "half_yearly" => "half_year_price",
        "yearly" => "year_price",
        "two_yearly" => "two_year_price",
        "three_yearly" => "three_year_price",
        "onetime" => "onetime_price",
        "reset_traffic" => "reset_price",
        _ => return None,
    };
    value_i64(plan.get(field))
}

fn period_months(period: &str) -> Option<i64> {
    match period_alias(period).as_str() {
        "monthly" => Some(1),
        "quarterly" => Some(3),
        "half_yearly" => Some(6),
        "yearly" => Some(12),
        "two_yearly" => Some(24),
        "three_yearly" => Some(36),
        _ => None,
    }
}

fn legacy_period(period: &str) -> String {
    match period_alias(period).as_str() {
        "monthly" => "month",
        "quarterly" => "quarter",
        "half_yearly" => "half_year",
        "yearly" => "year",
        "two_yearly" => "two_year",
        "three_yearly" => "three_year",
        "reset_traffic" => "reset",
        "onetime" => "onetime",
        other => other,
    }
    .to_owned()
}

async fn load_plan_by_id(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    plan_id: i64,
) -> Result<Option<Value>, sqlx::Error> {
    if !schema.has_table("v2_plan") || !schema.has_column("v2_plan", "id") {
        return Ok(None);
    }
    let sql = format!("{} WHERE id = ? LIMIT 1", plan_projection_sql(schema));
    let row = sqlx::query(&sql).bind(plan_id).fetch_optional(pool).await?;
    Ok(row.as_ref().map(plan_json))
}

fn order_projection_sql(schema: &SchemaSnapshot) -> String {
    let fields = [
        ("invite_user_id", "invite_user_id"),
        ("user_id", "user_id"),
        ("plan_id", "plan_id"),
        ("coupon_id", "coupon_id"),
        ("payment_id", "payment_id"),
        ("type", "type"),
        ("period", "period"),
        ("trade_no", "trade_no"),
        ("callback_no", "callback_no"),
        ("total_amount", "total_amount"),
        ("handling_amount", "handling_amount"),
        ("discount_amount", "discount_amount"),
        ("surplus_amount", "surplus_amount"),
        ("surplus_credit", "surplus_credit"),
        ("balance_amount", "balance_amount"),
        ("surplus_order_ids", "surplus_order_ids"),
        ("status", "status"),
        ("commission_status", "commission_status"),
        ("commission_balance", "commission_balance"),
        ("actual_commission_balance", "actual_commission_balance"),
        ("paid_at", "paid_at"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    let mut select = vec!["id".to_owned()];
    select.extend(
        fields
            .iter()
            .map(|(column, alias)| user_column_for_table(schema, "v2_order", column, alias)),
    );
    format!("SELECT {} FROM v2_order", select.join(", "))
}

fn order_json(row: &MySqlRow, plan: Option<Value>, payment: Option<Value>) -> Value {
    let period = row_string(row, "period").unwrap_or_default();
    let mut value = json!({
        "id": row_i64(row, "id"),
        "invite_user_id": json_number_or_string(row, "invite_user_id"),
        "user_id": json_number_or_string(row, "user_id"),
        "plan_id": json_number_or_string(row, "plan_id"),
        "coupon_id": json_number_or_string(row, "coupon_id"),
        "payment_id": json_number_or_string(row, "payment_id"),
        "type": json_number_or_string(row, "type"),
        "period": legacy_period(&period),
        "period_key": period_alias(&period),
        "trade_no": row_string(row, "trade_no"),
        "callback_no": row_string(row, "callback_no"),
        "total_amount": json_number_or_string(row, "total_amount"),
        "handling_amount": json_number_or_string(row, "handling_amount"),
        "discount_amount": json_number_or_string(row, "discount_amount"),
        "surplus_amount": json_number_or_string(row, "surplus_amount"),
        "surplus_credit": json_number_or_string(row, "surplus_credit"),
        "balance_amount": json_number_or_string(row, "balance_amount"),
        "surplus_order_ids": parse_json_column(row, "surplus_order_ids"),
        "status": json_number_or_string(row, "status"),
        "commission_status": json_number_or_string(row, "commission_status"),
        "commission_balance": json_number_or_string(row, "commission_balance"),
        "actual_commission_balance": json_number_or_string(row, "actual_commission_balance"),
        "paid_at": json_number_or_string(row, "paid_at"),
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at")
    });
    if let Some(plan) = plan {
        value["plan"] = plan;
    }
    if let Some(payment) = payment {
        value["payment"] = payment;
    }
    value
}

fn coupon_discount_cents(row: &MySqlRow, amount: i64) -> i64 {
    let value = json_number_or_string(row, "value")
        .as_f64()
        .or_else(|| row_string(row, "value").and_then(|value| value.parse::<f64>().ok()))
        .unwrap_or_default();
    let discount = if row_i64(row, "type").unwrap_or_default() == 2 {
        (amount as f64 * value / 100.0).round() as i64
    } else {
        value.round() as i64
    };
    discount.clamp(0, amount)
}

async fn user_order_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<OrderSaveRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    let required_order = [
        "user_id",
        "plan_id",
        "type",
        "period",
        "trade_no",
        "total_amount",
        "status",
        "commission_status",
        "commission_balance",
        "created_at",
        "updated_at",
    ];
    if !schema.has_table("v2_order")
        || required_order
            .iter()
            .any(|column| !schema.has_column("v2_order", column))
    {
        return xboard_failure(StatusCode::CONFLICT, "order_schema_incompatible");
    }
    let period = period_alias(&payload.period);
    if period.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "period_invalid");
    }
    let Some(plan) = (match load_plan_by_id(pool, schema, payload.plan_id).await {
        Ok(plan) => plan,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_query_failed"),
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "plan_not_found");
    };
    let sell = plan.get("sell").and_then(Value::as_bool).unwrap_or(true);
    let show = plan.get("show").and_then(Value::as_bool).unwrap_or(true);
    let renew = plan.get("renew").and_then(Value::as_bool).unwrap_or(true);
    let price = plan_price_cents_value(&plan, &period);
    let Some(price) = price else {
        return xboard_failure(StatusCode::UNPROCESSABLE_ENTITY, "period_not_available");
    };
    if price < 0 {
        return xboard_failure(StatusCode::UNPROCESSABLE_ENTITY, "plan_price_invalid");
    }
    let Some(user_row) = (match read_user_row(pool, schema, session.user_id).await {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "user_not_found");
    };
    let current_plan = row_i64(&user_row, "user_plan_id");
    let current_expired = row_i64(&user_row, "user_expired_at");
    let active = current_expired.is_none_or(|value| value == 0 || value > now_unix() as i64);
    let same_plan = current_plan == Some(payload.plan_id);
    if !sell && !same_plan {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_not_for_sale");
    }
    if same_plan && !renew && period != "reset_traffic" {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_renewal_disabled");
    }
    if !same_plan && !show && period != "reset_traffic" {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_not_available");
    }
    if period == "reset_traffic" && (!same_plan || !active) {
        return xboard_failure(StatusCode::BAD_REQUEST, "reset_requires_active_plan");
    }
    if !same_plan
        && let Some(capacity) = value_i64(plan.get("capacity_limit")).filter(|value| *value > 0)
    {
        let expiry_predicate = if schema.is_epoch_timestamp("v2_user", "expired_at") {
            "(expired_at IS NULL OR expired_at = 0 OR expired_at >= UNIX_TIMESTAMP())"
        } else {
            "(expired_at IS NULL OR expired_at >= CURRENT_TIMESTAMP)"
        };
        let count = sqlx::query(&format!(
            "SELECT COUNT(*) AS count FROM v2_user WHERE plan_id = ? AND banned = 0 AND {}",
            expiry_predicate
        ))
        .bind(payload.plan_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or(capacity);
        if count >= capacity {
            return xboard_failure(StatusCode::BAD_REQUEST, "plan_capacity_exhausted");
        }
    }
    let pending =
        sqlx::query("SELECT id FROM v2_order WHERE user_id = ? AND status IN (0, 1) LIMIT 1")
            .bind(session.user_id)
            .fetch_optional(pool)
            .await;
    if matches!(pending, Ok(Some(_))) {
        return xboard_failure(StatusCode::CONFLICT, "pending_order_exists");
    }
    if pending.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed");
    }
    let invite_commission = database_setting(pool, schema, "invite_commission")
        .await
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(10.0);
    let commission_first_time = setting_bool_value(
        database_setting(pool, schema, "commission_first_time_enable")
            .await
            .as_deref(),
        true,
    );
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_begin_failed"),
    };
    let Some(locked_user) = (match sqlx::query(&format!(
        "{} WHERE id = ? LIMIT 1 FOR UPDATE",
        user_projection_sql(schema)
    ))
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_lock_failed"),
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "user_not_found");
    };
    let duplicate = sqlx::query(
        "SELECT id FROM v2_order WHERE user_id = ? AND status IN (0, 1) LIMIT 1 FOR UPDATE",
    )
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await;
    match duplicate {
        Ok(Some(_)) => return xboard_failure(StatusCode::CONFLICT, "pending_order_exists"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
        Ok(None) => {}
    }
    let mut coupon_id = None;
    let mut discount_amount = 0_i64;
    if let Some(code) = payload
        .coupon_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !schema.has_table("v2_coupon") {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_invalid");
        }
        let coupon = match sqlx::query(
            "SELECT id, type, value, v2_coupon.show AS coupon_show, limit_use, limit_use_with_user, limit_plan_ids, limit_period, started_at, ended_at FROM v2_coupon WHERE code = ? LIMIT 1 FOR UPDATE",
        )
        .bind(code)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return xboard_failure(StatusCode::BAD_REQUEST, "coupon_invalid"),
            Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_query_failed"),
        };
        if row_i64(&coupon, "coupon_show").unwrap_or_default() == 0
            || row_i64(&coupon, "limit_use").is_some_and(|value| value <= 0)
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_invalid");
        }
        let now = now_unix() as i64;
        if row_i64(&coupon, "started_at").is_some_and(|value| value > now)
            || row_i64(&coupon, "ended_at").is_some_and(|value| value > 0 && value < now)
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_expired_or_not_started");
        }
        if let Some(ids) = json_list_values(&coupon, "limit_plan_ids")
            && !ids.iter().any(|value| {
                value.as_i64() == Some(payload.plan_id)
                    || value.as_str() == Some(&payload.plan_id.to_string())
            })
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_plan_not_allowed");
        }
        if let Some(periods) = json_list_values(&coupon, "limit_period")
            && !periods
                .iter()
                .filter_map(Value::as_str)
                .map(period_alias)
                .any(|value| value == period)
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_period_not_allowed");
        }
        if let Some(limit) = row_i64(&coupon, "limit_use_with_user") {
            let used = sqlx::query(
                "SELECT COUNT(*) AS count FROM v2_order WHERE coupon_id = ? AND user_id = ? AND status NOT IN (0, 2)",
            )
            .bind(row_i64(&coupon, "id").unwrap_or_default())
            .bind(session.user_id)
            .fetch_one(&mut *tx)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
            if used >= limit {
                return xboard_failure(StatusCode::BAD_REQUEST, "coupon_user_limit_reached");
            }
        }
        coupon_id = row_i64(&coupon, "id");
        discount_amount = coupon_discount_cents(&coupon, price);
        if row_i64(&coupon, "limit_use").is_some() {
            let updated = sqlx::query(
                "UPDATE v2_coupon SET limit_use = limit_use - 1 WHERE id = ? AND limit_use > 0",
            )
            .bind(coupon_id)
            .execute(&mut *tx)
            .await;
            if updated
                .map(|result| result.rows_affected() == 0)
                .unwrap_or(true)
            {
                return xboard_failure(StatusCode::CONFLICT, "coupon_exhausted");
            }
        }
    }
    let user_discount = row_string(&locked_user, "user_discount")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0)
        .clamp(0.0, 100.0);
    let user_discount_amount =
        ((price.saturating_sub(discount_amount) as f64) * user_discount / 100.0).round() as i64;
    discount_amount = discount_amount
        .saturating_add(user_discount_amount)
        .min(price);
    let mut total_amount = price.saturating_sub(discount_amount);
    let balance = row_i64(&locked_user, "user_balance")
        .unwrap_or_default()
        .max(0);
    let balance_amount = balance.min(total_amount);
    total_amount -= balance_amount;
    if balance_amount > 0 {
        let sql = if schema.has_column("v2_user", "updated_at") {
            format!(
                "UPDATE v2_user SET balance = balance - ?, {} WHERE id = ?",
                UPDATED_AT_ASSIGNMENT_SQL
            )
        } else {
            "UPDATE v2_user SET balance = balance - ? WHERE id = ?".to_owned()
        };
        if sqlx::query(&sql)
            .bind(balance_amount)
            .bind(session.user_id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "balance_update_failed");
        }
    }
    let order_type = if period == "reset_traffic" {
        4
    } else if same_plan && active {
        2
    } else if current_plan.is_some() && active {
        3
    } else {
        1
    };
    let invite_user_id = row_i64(&locked_user, "user_invite_user_id");
    let mut commission_balance = 0_i64;
    if let Some(inviter_id) = invite_user_id.filter(|_| total_amount > 0)
        && schema.has_column("v2_user", "commission_type")
        && schema.has_column("v2_user", "commission_rate")
    {
        let inviter = sqlx::query(
            "SELECT commission_type, commission_rate FROM v2_user WHERE id = ? LIMIT 1 FOR UPDATE",
        )
        .bind(inviter_id)
        .fetch_optional(&mut *tx)
        .await
        .ok()
        .flatten();
        if let Some(inviter) = inviter {
            let mut commission_type = row_i64(&inviter, "commission_type").unwrap_or_default();
            if commission_type == 0 {
                commission_type = if commission_first_time { 2 } else { 1 };
            }
            let eligible = if commission_type == 2 {
                sqlx::query(
                    "SELECT id FROM v2_order WHERE user_id = ? AND status NOT IN (0, 2) LIMIT 1",
                )
                .bind(session.user_id)
                .fetch_optional(&mut *tx)
                .await
                .ok()
                .flatten()
                .is_none()
            } else {
                true
            };
            if eligible {
                let rate = row_string(&inviter, "commission_rate")
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| *value > 0.0)
                    .unwrap_or(invite_commission)
                    .clamp(0.0, 100.0);
                commission_balance = ((total_amount as f64) * rate / 100.0).round() as i64;
            }
        }
    }
    let trade_no = Uuid::new_v4().simple().to_string();
    let created_at = epoch_or_now(schema, "v2_order", "created_at");
    let updated_at = epoch_or_now(schema, "v2_order", "updated_at");
    let sql = format!(
        "INSERT INTO v2_order (invite_user_id, user_id, plan_id, coupon_id, type, period, trade_no, total_amount, discount_amount, surplus_amount, surplus_credit, balance_amount, status, commission_status, commission_balance, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, ?, 0, 0, ?, {}, {})",
        created_at, updated_at
    );
    if sqlx::query(&sql)
        .bind(invite_user_id)
        .bind(session.user_id)
        .bind(payload.plan_id)
        .bind(coupon_id)
        .bind(order_type)
        .bind(&period)
        .bind(&trade_no)
        .bind(total_amount)
        .bind(discount_amount)
        .bind(balance_amount)
        .bind(commission_balance)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_create_failed");
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_commit_failed");
    }
    xboard_success(json!(trade_no))
}

async fn activate_order_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    state: &AppState,
    order_id: i64,
) -> Result<(), String> {
    let schema = &state.schema;
    let order = sqlx::query(
        "SELECT user_id, plan_id, period, type, surplus_credit, status, commission_balance FROM v2_order WHERE id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| "order_query_failed".to_owned())?
    .ok_or_else(|| "order_not_found".to_owned())?;
    let status = row_i64(&order, "status").unwrap_or_default();
    if status == 3 {
        return Ok(());
    }
    if status != 1 {
        return Err("order_not_processing".to_owned());
    }
    let plan_id = row_i64(&order, "plan_id").ok_or_else(|| "plan_id_missing".to_owned())?;
    let plan_sql = format!("{} WHERE id = ? LIMIT 1", plan_projection_sql(schema));
    let plan = sqlx::query(&plan_sql)
        .bind(plan_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| "plan_query_failed".to_owned())?
        .map(|row| plan_json(&row))
        .ok_or_else(|| "plan_not_found".to_owned())?;
    let user_id = row_i64(&order, "user_id").ok_or_else(|| "user_id_missing".to_owned())?;
    let user_sql = format!(
        "{} WHERE id = ? LIMIT 1 FOR UPDATE",
        user_projection_sql(schema)
    );
    let user = sqlx::query(&user_sql)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| "user_query_failed".to_owned())?
        .ok_or_else(|| "user_not_found".to_owned())?;
    let period = period_alias(&row_string(&order, "period").unwrap_or_default());
    let order_type = row_i64(&order, "type").unwrap_or_default();
    let mut assignments = Vec::<String>::new();
    let mut numeric_binds = Vec::<i64>::new();
    if period == "reset_traffic" {
        if schema.has_column("v2_user", "u") {
            assignments.push("u = 0".to_owned());
        }
        if schema.has_column("v2_user", "d") {
            assignments.push("d = 0".to_owned());
        }
        if schema.has_column("v2_user", "last_reset_at") {
            assignments.push(format!(
                "last_reset_at = {}",
                epoch_or_now(schema, "v2_user", "last_reset_at")
            ));
        }
    } else {
        let transfer_gb = value_i64(plan.get("transfer_enable"))
            .unwrap_or_default()
            .max(0);
        let transfer_bytes = transfer_gb.saturating_mul(1_073_741_824);
        if schema.has_column("v2_user", "plan_id") {
            assignments.push("plan_id = ?".to_owned());
            numeric_binds.push(plan_id);
        }
        if schema.has_column("v2_user", "group_id") {
            assignments.push("group_id = ?".to_owned());
            numeric_binds.push(value_i64(plan.get("group_id")).unwrap_or_default());
        }
        if schema.has_column("v2_user", "transfer_enable") {
            assignments.push("transfer_enable = ?".to_owned());
            numeric_binds.push(transfer_bytes);
        }
        if schema.has_column("v2_user", "speed_limit") {
            assignments.push("speed_limit = ?".to_owned());
            numeric_binds.push(value_i64(plan.get("speed_limit")).unwrap_or_default());
        }
        if schema.has_column("v2_user", "device_limit") {
            assignments.push("device_limit = ?".to_owned());
            numeric_binds.push(value_i64(plan.get("device_limit")).unwrap_or_default());
        }
        if (order_type == 1 || row_i64(&user, "user_plan_id").is_none())
            && schema.has_column("v2_user", "u")
        {
            assignments.push("u = 0".to_owned());
        }
        if (order_type == 1 || row_i64(&user, "user_plan_id").is_none())
            && schema.has_column("v2_user", "d")
        {
            assignments.push("d = 0".to_owned());
        }
        if schema.has_column("v2_user", "expired_at") {
            if period == "onetime" {
                assignments.push("expired_at = NULL".to_owned());
            } else if let Some(months) = period_months(&period) {
                let expired = if schema.is_epoch_timestamp("v2_user", "expired_at") {
                    format!(
                        "expired_at = UNIX_TIMESTAMP(DATE_ADD(FROM_UNIXTIME(CASE WHEN expired_at IS NULL OR expired_at < UNIX_TIMESTAMP() THEN UNIX_TIMESTAMP() ELSE expired_at END), INTERVAL {months} MONTH))"
                    )
                } else {
                    format!(
                        "expired_at = DATE_ADD(CASE WHEN expired_at IS NULL OR expired_at < CURRENT_TIMESTAMP THEN CURRENT_TIMESTAMP ELSE expired_at END, INTERVAL {months} MONTH)"
                    )
                };
                assignments.push(expired);
            } else {
                return Err("period_invalid".to_owned());
            }
        }
    }
    if assignments.is_empty() {
        return Err("user_entitlement_schema_incompatible".to_owned());
    }
    if schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let update_sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    let mut update = sqlx::query(&update_sql);
    for value in numeric_binds {
        update = update.bind(value);
    }
    update = update.bind(user_id);
    if update
        .execute(&mut **tx)
        .await
        .map_err(|_| "user_entitlement_update_failed".to_owned())?
        .rows_affected()
        == 0
    {
        return Err("user_not_found".to_owned());
    }
    let mut order_assignments = vec!["status = 3".to_owned()];
    if schema.has_column("v2_order", "paid_at") {
        order_assignments.push("paid_at = COALESCE(paid_at, UNIX_TIMESTAMP())".to_owned());
    }
    if schema.has_column("v2_order", "updated_at") {
        order_assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let order_update = format!(
        "UPDATE v2_order SET {} WHERE id = ?",
        order_assignments.join(", ")
    );
    sqlx::query(&order_update)
        .bind(order_id)
        .execute(&mut **tx)
        .await
        .map_err(|_| "order_complete_failed".to_owned())?;
    if schema.has_table("v2_commission_log")
        && row_i64(&order, "commission_balance").unwrap_or_default() > 0
    {
        let required = [
            "invite_user_id",
            "user_id",
            "trade_no",
            "order_amount",
            "get_amount",
            "created_at",
            "updated_at",
        ];
        if required
            .iter()
            .all(|column| schema.has_column("v2_commission_log", column))
        {
            let commission_sql = format!(
                "INSERT INTO v2_commission_log (invite_user_id, user_id, trade_no, order_amount, get_amount, created_at, updated_at) SELECT invite_user_id, user_id, trade_no, total_amount, commission_balance, {}, {} FROM v2_order WHERE id = ?",
                epoch_or_now(schema, "v2_commission_log", "created_at"),
                epoch_or_now(schema, "v2_commission_log", "updated_at")
            );
            let _ = sqlx::query(&commission_sql)
                .bind(order_id)
                .execute(&mut **tx)
                .await;
        }
    }
    Ok(())
}

async fn user_order_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<OrderTradeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "checkout_begin_failed");
        }
    };
    let order = match sqlx::query(
        "SELECT id, total_amount, status FROM v2_order WHERE trade_no = ? AND user_id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(payload.trade_no.trim())
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::BAD_REQUEST, "order_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    };
    if row_i64(&order, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_not_pending");
    }
    let amount = row_i64(&order, "total_amount").unwrap_or_default();
    if amount < 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_amount_invalid");
    }
    if amount > 0 {
        let Some(method) = payload.method else {
            return xboard_failure(StatusCode::BAD_REQUEST, "payment_method_required");
        };
        if !state.schema.has_table("v2_payment")
            || !state.schema.has_column("v2_payment", "config")
            || !state.schema.has_column("v2_payment", "uuid")
        {
            return xboard_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "payment_provider_not_configured",
            );
        }
        let payment = sqlx::query(
            "SELECT id, payment, uuid, config AS payment_config, notify_domain FROM v2_payment WHERE id = ? AND enable <> 0 LIMIT 1",
        )
            .bind(method)
            .fetch_optional(&mut *tx)
            .await;
        let Ok(Some(payment)) = payment else {
            return xboard_failure(StatusCode::BAD_REQUEST, "payment_method_unavailable");
        };
        let payment_name = row_string(&payment, "payment").unwrap_or_default();
        if !payment_name.eq_ignore_ascii_case("epay") {
            return xboard_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "payment_provider_not_configured",
            );
        }
        let Some(mut config) = epay_config(&payment) else {
            return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "payment_config_invalid");
        };
        if let Some(domain) = row_string(&payment, "notify_domain")
            && !domain.trim().is_empty()
        {
            config.insert("notify_domain".to_owned(), json!(domain));
        }
        let Some(uuid) = row_string(&payment, "uuid") else {
            return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "payment_config_invalid");
        };
        let Some(url) = epay_payment_url(&config, &uuid, &payload.trade_no, amount) else {
            return xboard_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "payment_public_url_or_config_missing",
            );
        };
        if state.schema.has_column("v2_order", "payment_id") {
            let update_payment =
                sqlx::query("UPDATE v2_order SET payment_id = ? WHERE id = ? AND status = 0")
                    .bind(method)
                    .bind(row_i64(&order, "id").unwrap_or_default())
                    .execute(&mut *tx)
                    .await;
            if update_payment.is_err() {
                return xboard_failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "checkout_payment_update_failed",
                );
            }
        }
        if tx.commit().await.is_err() {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "checkout_commit_failed");
        }
        return Json(json!({"type": 1, "data": url})).into_response();
    }
    let order_id = row_i64(&order, "id").unwrap_or_default();
    let process = sqlx::query(
        "UPDATE v2_order SET status = 1, paid_at = UNIX_TIMESTAMP(), callback_no = ? WHERE id = ? AND status = 0",
    )
    .bind(&payload.trade_no)
    .bind(order_id)
    .execute(&mut *tx)
    .await;
    match process {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return xboard_failure(StatusCode::CONFLICT, "order_not_pending"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_process_failed"),
    }
    if let Err(message) = activate_order_tx(&mut tx, &state, order_id).await {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, message);
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "checkout_commit_failed");
    }
    (StatusCode::OK, Json(json!({"type": -1, "data": true}))).into_response()
}

async fn user_order_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(payload): Query<OrderTradeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("SELECT status FROM v2_order WHERE trade_no = ? AND user_id = ? LIMIT 1")
        .bind(payload.trade_no.trim())
        .bind(session.user_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => xboard_success(json!(row_i64(&row, "status").unwrap_or_default())),
        Ok(None) => xboard_failure(StatusCode::BAD_REQUEST, "order_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    }
}

async fn user_order_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(payload): Query<OrderTradeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let sql = format!(
        "{} WHERE user_id = ? AND trade_no = ? LIMIT 1",
        order_projection_sql(&state.schema)
    );
    let row = match sqlx::query(&sql)
        .bind(session.user_id)
        .bind(payload.trade_no.trim())
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::BAD_REQUEST, "order_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    };
    let plan = if let Some(plan_id) = row_i64(&row, "plan_id") {
        let plan_sql = format!(
            "{} WHERE id = ? LIMIT 1",
            plan_projection_sql(&state.schema)
        );
        sqlx::query(&plan_sql)
            .bind(plan_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .map(|item| plan_json(&item))
    } else {
        None
    };
    let payment = if let Some(payment_id) = row_i64(&row, "payment_id") {
        if state.schema.has_table("v2_payment") {
            sqlx::query(
                "SELECT id, name, payment, icon, handling_fee_fixed, handling_fee_percent FROM v2_payment WHERE id = ? LIMIT 1",
            )
            .bind(payment_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .map(|item| {
                json!({
                    "id": row_i64(&item, "id"),
                    "name": row_string(&item, "name"),
                    "payment": row_string(&item, "payment"),
                    "icon": row_string(&item, "icon"),
                    "handling_fee_fixed": json_number_or_string(&item, "handling_fee_fixed"),
                    "handling_fee_percent": json_number_or_string(&item, "handling_fee_percent")
                })
            })
        } else {
            None
        }
    } else {
        None
    };
    xboard_success(order_json(&row, plan, payment))
}

async fn user_payment_methods(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_payment") {
        return xboard_success(json!([]));
    }
    let rows = match sqlx::query(
        "SELECT id, name, payment, icon, handling_fee_fixed, handling_fee_percent FROM v2_payment WHERE enable <> 0 ORDER BY sort ASC, id ASC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_query_failed"),
    };
    xboard_success(json!(
        rows.iter()
            .map(|row| json!({
                "id": row_i64(row, "id"),
                "name": row_string(row, "name"),
                "payment": row_string(row, "payment"),
                "icon": row_string(row, "icon"),
                "handling_fee_fixed": json_number_or_string(row, "handling_fee_fixed"),
                "handling_fee_percent": json_number_or_string(row, "handling_fee_percent")
            }))
            .collect::<Vec<_>>()
    ))
}

async fn user_order_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<OrderTradeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "cancel_begin_failed"),
    };
    let row = match sqlx::query(
        "SELECT id, balance_amount, status FROM v2_order WHERE trade_no = ? AND user_id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(payload.trade_no.trim())
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::BAD_REQUEST, "order_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    };
    if row_i64(&row, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_not_pending");
    }
    let refund = row_i64(&row, "balance_amount").unwrap_or_default().max(0);
    let order_id = row_i64(&row, "id").unwrap_or_default();
    let cancelled = sqlx::query("UPDATE v2_order SET status = 2 WHERE id = ? AND status = 0")
        .bind(order_id)
        .execute(&mut *tx)
        .await;
    match cancelled {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return xboard_failure(StatusCode::CONFLICT, "order_not_pending"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_cancel_failed"),
    }
    if refund > 0 {
        let sql = if state.schema.has_column("v2_user", "updated_at") {
            format!(
                "UPDATE v2_user SET balance = balance + ?, {} WHERE id = ?",
                UPDATED_AT_ASSIGNMENT_SQL
            )
        } else {
            "UPDATE v2_user SET balance = balance + ? WHERE id = ?".to_owned()
        };
        if sqlx::query(&sql)
            .bind(refund)
            .bind(session.user_id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_refund_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "cancel_commit_failed");
    }
    xboard_success(json!(true))
}

async fn user_notices(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ContentQuery>,
) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_notice") {
        return (StatusCode::OK, Json(json!({"data": [], "total": 0}))).into_response();
    }
    let current = query.current.unwrap_or(1).clamp(1, 10_000) as i64;
    let offset = (current - 1) * 5;
    let total = sqlx::query("SELECT COUNT(*) AS count FROM v2_notice WHERE `show` <> 0")
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or_default();
    let rows = match sqlx::query(
        "SELECT id, sort, title, content, `show`, img_url, tags, created_at, updated_at FROM v2_notice WHERE `show` <> 0 ORDER BY sort ASC, id DESC LIMIT ? OFFSET ?",
    )
    .bind(5_i64)
    .bind(offset)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "notice_query_failed"),
    };
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id"),
                "sort": row_i64(row, "sort"),
                "title": row_string(row, "title"),
                "content": row_string(row, "content"),
                "show": row_i64(row, "show").unwrap_or_default() != 0,
                "img_url": row_string(row, "img_url"),
                "tags": row_string(row, "tags"),
                "created_at": row_i64(row, "created_at"),
                "updated_at": row_i64(row, "updated_at")
            })
        })
        .collect::<Vec<_>>();
    (StatusCode::OK, Json(json!({"data": items, "total": total}))).into_response()
}

async fn user_knowledge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ContentQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_knowledge") {
        return xboard_failure(StatusCode::CONFLICT, "schema_missing_v2_knowledge");
    }
    let user = read_user_row(pool, &state.schema, session.user_id)
        .await
        .ok()
        .flatten();
    let subscribe = user
        .as_ref()
        .and_then(|row| row_string(row, "user_token"))
        .map(|token| subscription_url(&token));
    let mut sql = String::from(
        "SELECT id, language, category, title, body, sort, `show`, created_at, updated_at FROM v2_knowledge WHERE `show` <> 0",
    );
    let mut binds = Vec::<String>::new();
    if let Some(language) = query
        .language
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        sql.push_str(" AND language = ?");
        binds.push(language.trim().to_owned());
    }
    if let Some(category) = query
        .category
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        sql.push_str(" AND category = ?");
        binds.push(category.trim().to_owned());
    }
    if let Some(keyword) = query
        .keyword
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        sql.push_str(" AND (title LIKE ? OR body LIKE ?)");
        let keyword = format!("%{}%", keyword.trim());
        binds.push(keyword.clone());
        binds.push(keyword);
    }
    if let Some(id) = query.id {
        sql.push_str(" AND id = ?");
        binds.push(id.to_string());
    }
    sql.push_str(" ORDER BY sort ASC, id ASC");
    if query.id.is_none() {
        sql.push_str(" LIMIT 500");
    }
    let mut request = sqlx::query(&sql);
    for bind in binds {
        request = request.bind(bind);
    }
    let rows = match request.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "knowledge_query_failed");
        }
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let mut body = row_string(&row, "body").unwrap_or_default();
        body = body.replace("{{siteName}}", "7Board");
        if let Some(subscribe) = &subscribe {
            body = body
                .replace("{{subscribeUrl}}", subscribe)
                .replace("{{urlEncodeSubscribeUrl}}", &url_component(subscribe))
                .replace(
                    "{{safeBase64SubscribeUrl}}",
                    &base64_encode(subscribe.as_bytes(), true, false),
                );
        }
        items.push(json!({
            "id": row_i64(&row, "id"),
            "language": row_string(&row, "language"),
            "category": row_string(&row, "category"),
            "title": row_string(&row, "title"),
            "body": body,
            "sort": row_i64(&row, "sort"),
            "show": row_i64(&row, "show").unwrap_or_default() != 0,
            "created_at": row_i64(&row, "created_at"),
            "updated_at": row_i64(&row, "updated_at")
        }));
    }
    if query.id.is_some() {
        match items.into_iter().next() {
            Some(item) => xboard_success(item),
            None => xboard_failure(StatusCode::NOT_FOUND, "article_not_found"),
        }
    } else {
        let mut grouped = serde_json::Map::new();
        for item in items {
            let category = item["category"].as_str().unwrap_or("other").to_owned();
            grouped
                .entry(category)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("knowledge category array")
                .push(item);
        }
        xboard_success(Value::Object(grouped))
    }
}

async fn user_knowledge_categories(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_knowledge") {
        return xboard_success(json!([]));
    }
    let rows = match sqlx::query(
        "SELECT DISTINCT category FROM v2_knowledge WHERE `show` <> 0 ORDER BY category ASC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "knowledge_query_failed");
        }
    };
    xboard_success(json!(
        rows.iter()
            .filter_map(|row| row_string(row, "category"))
            .collect::<Vec<_>>()
    ))
}

async fn user_traffic_log(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_stat_user") {
        return xboard_success(json!([]));
    }
    let start = now_unix().saturating_sub(31 * 86_400) as i64;
    let rows = match sqlx::query(
        "SELECT id, user_id, server_rate, u, d, record_type, record_at, created_at, updated_at FROM v2_stat_user WHERE user_id = ? AND record_at >= ? ORDER BY record_at DESC LIMIT 5000",
    )
    .bind(session.user_id)
    .bind(start)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "traffic_log_query_failed"),
    };
    xboard_success(json!(
        rows.iter()
            .map(|row| json!({
                "id": row_i64(row, "id"),
                "user_id": row_i64(row, "user_id"),
                "server_rate": json_number_or_string(row, "server_rate"),
                "u": json_number_or_string(row, "u"),
                "d": json_number_or_string(row, "d"),
                "record_type": row_string(row, "record_type"),
                "record_at": row_i64(row, "record_at"),
                "created_at": row_i64(row, "created_at"),
                "updated_at": row_i64(row, "updated_at")
            }))
            .collect::<Vec<_>>()
    ))
}

async fn user_comm_config(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    guest_comm_config(State(state)).await
}

async fn user_telegram_get_bot_info(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    // The old controller performs an outbound Telegram getMe call.  Keeping a
    // route-level error is safer than returning a fabricated username when
    // this Rust service has no Telegram HTTP client configured.
    xboard_failure(
        StatusCode::NOT_IMPLEMENTED,
        "telegram_bot_probe_not_configured",
    )
}

async fn user_stripe_key(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    xboard_failure(StatusCode::NOT_FOUND, "stripe_public_key_not_configured")
}

async fn telegram_webhook(
    State(state): State<AppState>,
    Query(query): Query<TelegramWebhookQuery>,
    body: Bytes,
) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let settings = database_settings(pool, &state.schema).await;
    let Some(bot_token) = settings
        .get("telegram_bot_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::NOT_IMPLEMENTED, "telegram_bot_not_configured");
    };
    let expected = md5_hex(bot_token);
    if query.access_token.as_deref().map(str::trim) != Some(expected.as_str()) {
        return xboard_failure(StatusCode::UNAUTHORIZED, "access_token_invalid");
    }
    if body.len() > 512 * 1024 {
        return xboard_failure(StatusCode::PAYLOAD_TOO_LARGE, "telegram_payload_too_large");
    }
    let _ = body;
    xboard_failure(
        StatusCode::NOT_IMPLEMENTED,
        "telegram_webhook_handler_not_configured",
    )
}

fn ticket_schema_ready(schema: &SchemaSnapshot) -> bool {
    [
        ("v2_ticket", "id"),
        ("v2_ticket", "user_id"),
        ("v2_ticket", "subject"),
        ("v2_ticket", "level"),
        ("v2_ticket", "status"),
        ("v2_ticket", "reply_status"),
        ("v2_ticket", "last_reply_user_id"),
        ("v2_ticket", "created_at"),
        ("v2_ticket", "updated_at"),
        ("v2_ticket_message", "id"),
        ("v2_ticket_message", "user_id"),
        ("v2_ticket_message", "ticket_id"),
        ("v2_ticket_message", "message"),
        ("v2_ticket_message", "created_at"),
        ("v2_ticket_message", "updated_at"),
    ]
    .iter()
    .all(|(table, column)| schema.has_column(table, column))
}

fn ticket_json(row: &MySqlRow) -> Value {
    json!({
        "id": json_number_or_string(row, "id"),
        "user_id": json_number_or_string(row, "user_id"),
        "subject": row_string(row, "subject").unwrap_or_default(),
        "level": json_number_or_string(row, "level"),
        "status": json_number_or_string(row, "status"),
        "reply_status": json_number_or_string(row, "reply_status"),
        "last_reply_user_id": json_number_or_string(row, "last_reply_user_id"),
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at"),
    })
}

fn ticket_message_json(row: &MySqlRow, owner_id: i64) -> Value {
    let user_id = row_i64(row, "user_id").unwrap_or_default();
    json!({
        "id": json_number_or_string(row, "id"),
        "user_id": json_number_or_string(row, "user_id"),
        "ticket_id": json_number_or_string(row, "ticket_id"),
        "message": row_string(row, "message").unwrap_or_default(),
        "is_me": user_id == owner_id,
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at"),
    })
}

async fn user_ticket_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TicketFetchQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    if let Some(ticket_id) = query.id {
        let ticket = match sqlx::query(
            "SELECT id, user_id, subject, level, status, reply_status, last_reply_user_id, created_at, updated_at \
             FROM v2_ticket WHERE id = ? AND user_id = ? LIMIT 1",
        )
        .bind(ticket_id)
        .bind(session.user_id)
        .fetch_optional(pool)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "ticket_not_found"),
            Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_query_failed"),
        };
        let messages = match sqlx::query(
            "SELECT id, user_id, ticket_id, message, created_at, updated_at \
             FROM v2_ticket_message WHERE ticket_id = ? ORDER BY id ASC LIMIT 500",
        )
        .bind(ticket_id)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => rows
                .iter()
                .map(|row| ticket_message_json(row, session.user_id))
                .collect::<Vec<_>>(),
            Err(_) => {
                return xboard_failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "ticket_message_query_failed",
                );
            }
        };
        let mut value = ticket_json(&ticket);
        value["message"] = json!(messages);
        return xboard_success(value);
    }
    match sqlx::query(
        "SELECT id, user_id, subject, level, status, reply_status, last_reply_user_id, created_at, updated_at \
         FROM v2_ticket WHERE user_id = ? ORDER BY id DESC LIMIT 200",
    )
    .bind(session.user_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => xboard_success(json!(rows.iter().map(ticket_json).collect::<Vec<_>>())),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_query_failed"),
    }
}

async fn user_ticket_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TicketSaveRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let subject = match validate_text(&payload.subject, "subject", 255) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "ticket_subject_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let message = match validate_text(&payload.message, "message", 16 * 1024) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "ticket_message_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_begin_failed"),
    };
    let ticket_sql = format!(
        "INSERT INTO v2_ticket (user_id, subject, level, status, reply_status, last_reply_user_id, created_at, updated_at) \
         VALUES (?, ?, ?, 0, 1, ?, {}, {})",
        epoch_or_now(&state.schema, "v2_ticket", "created_at"),
        epoch_or_now(&state.schema, "v2_ticket", "updated_at")
    );
    let ticket = match sqlx::query(&ticket_sql)
        .bind(session.user_id)
        .bind(subject)
        .bind(payload.level.unwrap_or(1).clamp(1, 3))
        .bind(session.user_id)
        .execute(&mut *tx)
        .await
    {
        Ok(result) => result,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_create_failed"),
    };
    let ticket_id = ticket.last_insert_id() as i64;
    let message_sql = format!(
        "INSERT INTO v2_ticket_message (user_id, ticket_id, message, created_at, updated_at) VALUES (?, ?, ?, {}, {})",
        epoch_or_now(&state.schema, "v2_ticket_message", "created_at"),
        epoch_or_now(&state.schema, "v2_ticket_message", "updated_at")
    );
    if sqlx::query(&message_sql)
        .bind(session.user_id)
        .bind(ticket_id)
        .bind(message)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ticket_message_create_failed",
        );
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_commit_failed");
    }
    record_audit(
        &state,
        &session,
        "ticket.create",
        "ticket",
        Some(ticket_id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn user_ticket_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TicketMessageRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let message = match validate_text(&payload.message, "message", 16 * 1024) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "ticket_message_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_begin_failed"),
    };
    let ticket = match sqlx::query(
        "SELECT id, status FROM v2_ticket WHERE id = ? AND user_id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(payload.id)
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "ticket_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_query_failed"),
    };
    if row_i64(&ticket, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "ticket_closed");
    }
    let message_sql = format!(
        "INSERT INTO v2_ticket_message (user_id, ticket_id, message, created_at, updated_at) VALUES (?, ?, ?, {}, {})",
        epoch_or_now(&state.schema, "v2_ticket_message", "created_at"),
        epoch_or_now(&state.schema, "v2_ticket_message", "updated_at")
    );
    if sqlx::query(&message_sql)
        .bind(session.user_id)
        .bind(payload.id)
        .bind(message)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ticket_message_create_failed",
        );
    }
    let update_sql = format!(
        "UPDATE v2_ticket SET reply_status = 1, last_reply_user_id = ?, {} WHERE id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    if sqlx::query(&update_sql)
        .bind(session.user_id)
        .bind(payload.id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_update_failed");
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_commit_failed");
    }
    record_audit(
        &state,
        &session,
        "ticket.reply",
        "ticket",
        Some(payload.id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn user_ticket_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TicketIdRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let update_sql = format!(
        "UPDATE v2_ticket SET status = 1, {} WHERE id = ? AND user_id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    match sqlx::query(&update_sql)
        .bind(payload.id)
        .bind(session.user_id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &session,
                "ticket.close",
                "ticket",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "ticket_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_close_failed"),
    }
}

async fn user_ticket_withdraw(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TicketWithdrawRequest>,
) -> Response {
    let method = payload.withdraw_method.trim();
    let account = payload.withdraw_account.trim();
    if method.is_empty() || account.is_empty() || method.len() > 64 || account.len() > 255 {
        return xboard_failure(StatusCode::BAD_REQUEST, "withdraw_parameter_invalid");
    }
    user_ticket_save(
        State(state),
        headers,
        Json(TicketSaveRequest {
            subject: "[Commission Withdrawal Request]".to_owned(),
            level: Some(2),
            // The shared ticket validator rejects control characters. Keep the
            // two fields unambiguous while remaining valid XBoard ticket text.
            message: format!("Withdrawal method: {method}; Withdrawal account: {account}"),
        }),
    )
    .await
}

fn gift_card_schema_ready(schema: &SchemaSnapshot) -> bool {
    [
        ("v2_gift_card_code", "id"),
        ("v2_gift_card_code", "template_id"),
        ("v2_gift_card_code", "code"),
        ("v2_gift_card_code", "status"),
        ("v2_gift_card_code", "user_id"),
        ("v2_gift_card_code", "used_at"),
        ("v2_gift_card_code", "expires_at"),
        ("v2_gift_card_code", "actual_rewards"),
        ("v2_gift_card_code", "usage_count"),
        ("v2_gift_card_code", "max_usage"),
        ("v2_gift_card_code", "created_at"),
        ("v2_gift_card_code", "updated_at"),
        ("v2_gift_card_template", "id"),
        ("v2_gift_card_template", "name"),
        ("v2_gift_card_template", "description"),
        ("v2_gift_card_template", "type"),
        ("v2_gift_card_template", "status"),
        ("v2_gift_card_template", "conditions"),
        ("v2_gift_card_template", "rewards"),
        ("v2_gift_card_template", "limits"),
        ("v2_gift_card_template", "special_config"),
        ("v2_gift_card_template", "icon"),
        ("v2_gift_card_template", "background_image"),
        ("v2_gift_card_template", "theme_color"),
        ("v2_gift_card_template", "created_at"),
        ("v2_gift_card_template", "updated_at"),
        ("v2_gift_card_usage", "id"),
        ("v2_gift_card_usage", "code_id"),
        ("v2_gift_card_usage", "template_id"),
        ("v2_gift_card_usage", "user_id"),
        ("v2_gift_card_usage", "rewards_given"),
        ("v2_gift_card_usage", "invite_rewards"),
        ("v2_gift_card_usage", "multiplier_applied"),
        ("v2_gift_card_usage", "created_at"),
    ]
    .iter()
    .all(|(table, column)| schema.has_column(table, column))
}

fn gift_card_type_name(value: i64) -> &'static str {
    match value {
        1 => "balance",
        2 => "traffic",
        3 => "plan",
        4 => "device",
        5 => "mixed",
        99 => "mystery",
        _ => "custom",
    }
}

fn gift_card_object(row: &MySqlRow, column: &str) -> Value {
    parse_json_column(row, column)
}

fn gift_card_code_info(row: &MySqlRow) -> Value {
    let template_type = row_i64(row, "template_type").unwrap_or_default();
    json!({
        "code": row_string(row, "code").unwrap_or_default(),
        "template": {
            "name": row_string(row, "template_name").unwrap_or_default(),
            "description": row_string(row, "template_description").unwrap_or_default(),
            "type": template_type,
            "type_name": gift_card_type_name(template_type),
            "icon": row_string(row, "template_icon").unwrap_or_default(),
            "background_image": row_string(row, "template_background_image").unwrap_or_default(),
            "theme_color": row_string(row, "template_theme_color").unwrap_or_else(|| "#1890ff".to_owned()),
        },
        "status": row_i64(row, "status").unwrap_or_default(),
        "status_name": if row_i64(row, "status").unwrap_or_default() == 0 { "available" } else { "used" },
        "expires_at": json_number_or_string(row, "expires_at"),
        "usage_count": json_number_or_string(row, "usage_count"),
        "max_usage": json_number_or_string(row, "max_usage"),
        "actual_rewards": gift_card_object(row, "actual_rewards"),
        "plan_info": Value::Null,
    })
}

async fn gift_card_row(
    pool: &MySqlPool,
    code: &str,
    for_update: bool,
) -> Result<Option<MySqlRow>, sqlx::Error> {
    let lock = if for_update { " FOR UPDATE" } else { "" };
    let sql = format!(
        "SELECT c.id, c.template_id, c.code, c.status, c.user_id, c.used_at, c.expires_at, \
         CAST(c.actual_rewards AS CHAR) AS actual_rewards, c.usage_count, c.max_usage, c.created_at, c.updated_at, \
         t.name AS template_name, t.description AS template_description, t.type AS template_type, \
         t.status AS template_status, CAST(t.conditions AS CHAR) AS template_conditions, \
         CAST(t.rewards AS CHAR) AS template_rewards, CAST(t.limits AS CHAR) AS template_limits, \
         CAST(t.special_config AS CHAR) AS template_special_config, t.icon AS template_icon, \
         t.background_image AS template_background_image, t.theme_color AS template_theme_color, \
         t.created_at AS template_created_at, t.updated_at AS template_updated_at \
         FROM v2_gift_card_code c JOIN v2_gift_card_template t ON t.id = c.template_id \
         WHERE c.code = ? LIMIT 1{}",
        lock
    );
    sqlx::query(&sql).bind(code).fetch_optional(pool).await
}

fn gift_card_available(row: &MySqlRow, now: i64) -> bool {
    row_i64(row, "template_status").unwrap_or_default() != 0
        && row_i64(row, "status").unwrap_or_default() == 0
        && row_i64(row, "usage_count").unwrap_or_default()
            < row_i64(row, "max_usage").unwrap_or(1).max(1)
        && row_i64(row, "expires_at").is_none_or(|expires_at| expires_at == 0 || expires_at >= now)
}

async fn user_gift_card_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<GiftCardCodeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let code = payload.code.trim();
    if code.is_empty() || code.len() > 32 {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_code_invalid");
    }
    let Some(row) = (match gift_card_row(pool, code, false).await {
        Ok(row) => row,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed");
        }
    }) else {
        return xboard_failure(StatusCode::NOT_FOUND, "gift_card_not_found");
    };
    let mut can_redeem = gift_card_available(&row, now_unix() as i64);
    let mut reason = if can_redeem {
        None
    } else {
        Some("gift_card_unavailable")
    };
    if can_redeem
        && let Some(conditions) = parse_json_column(&row, "template_conditions").as_object()
        && conditions
            .get("new_user")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        let has_plan = sqlx::query("SELECT plan_id FROM v2_user WHERE id = ? LIMIT 1")
            .bind(session.user_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .and_then(|user| row_i64(&user, "plan_id"))
            .is_some_and(|plan_id| plan_id > 0);
        if has_plan {
            can_redeem = false;
            reason = Some("gift_card_new_user_only");
        }
    }
    xboard_success(json!({
        "code_info": gift_card_code_info(&row),
        "reward_preview": gift_card_object(&row, "template_rewards"),
        "can_redeem": can_redeem,
        "reason": reason,
    }))
}

async fn user_gift_card_redeem(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<GiftCardCodeRequest>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let code = payload.code.trim();
    if code.is_empty() || code.len() > 32 {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_code_invalid");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_begin_failed");
        }
    };
    let row = match sqlx::query(
        "SELECT c.id, c.template_id, c.code, c.status, c.user_id, c.used_at, c.expires_at, \
         CAST(c.actual_rewards AS CHAR) AS actual_rewards, c.usage_count, c.max_usage, c.created_at, c.updated_at, \
         t.name AS template_name, t.description AS template_description, t.type AS template_type, \
         t.status AS template_status, CAST(t.conditions AS CHAR) AS template_conditions, \
         CAST(t.rewards AS CHAR) AS template_rewards, CAST(t.limits AS CHAR) AS template_limits, \
         CAST(t.special_config AS CHAR) AS template_special_config, t.icon AS template_icon, \
         t.background_image AS template_background_image, t.theme_color AS template_theme_color \
         FROM v2_gift_card_code c JOIN v2_gift_card_template t ON t.id = c.template_id \
         WHERE c.code = ? LIMIT 1 FOR UPDATE",
    )
    .bind(code)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "gift_card_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed"),
    };
    if !gift_card_available(&row, now_unix() as i64) {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_unavailable");
    }
    let user = match sqlx::query(
        "SELECT id, plan_id, expired_at, transfer_enable, device_limit, balance, commission_balance, invite_user_id \
         FROM v2_user WHERE id = ? LIMIT 1 FOR UPDATE",
    )
    .bind(session.user_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    };
    if let Some(conditions) = parse_json_column(&row, "template_conditions").as_object() {
        if conditions
            .get("new_user")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && row_i64(&user, "plan_id").is_some_and(|plan_id| plan_id > 0)
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_new_user_only");
        }
        if let Some(plan_ids) = conditions.get("plan_ids").and_then(Value::as_array) {
            let current_plan = row_i64(&user, "plan_id");
            if !plan_ids
                .iter()
                .filter_map(|value| value_i64(Some(value)))
                .any(|plan_id| Some(plan_id) == current_plan)
            {
                return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_plan_condition_failed");
            }
        }
    }
    if let Some(limits) = parse_json_column(&row, "template_limits").as_object()
        && let Some(max_per_user) = limits
            .get("per_user")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
    {
        let used = sqlx::query(
            "SELECT COUNT(*) AS count FROM v2_gift_card_usage WHERE template_id = ? AND user_id = ?",
        )
        .bind(row_i64(&row, "template_id").unwrap_or_default())
        .bind(session.user_id)
        .fetch_one(&mut *tx)
        .await
        .ok()
        .and_then(|value| row_i64(&value, "count"))
        .unwrap_or_default();
        if used >= max_per_user {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_usage_limit_reached");
        }
    }
    let mut rewards = gift_card_object(&row, "template_rewards");
    if row_i64(&row, "template_type") == Some(99) {
        let actual = gift_card_object(&row, "actual_rewards");
        if actual.is_object() {
            rewards = actual;
        }
    }
    let mut assignments = Vec::new();
    let mut numeric_binds = Vec::new();
    if let Some(balance) = value_i64(rewards.get("balance")).filter(|value| *value > 0) {
        assignments.push("balance = balance + ?".to_owned());
        numeric_binds.push(balance);
    }
    if let Some(transfer) = value_i64(rewards.get("transfer_enable")).filter(|value| *value > 0) {
        assignments.push("transfer_enable = transfer_enable + ?".to_owned());
        numeric_binds.push(transfer);
    }
    if let Some(device_limit) = value_i64(rewards.get("device_limit")).filter(|value| *value > 0) {
        assignments.push("device_limit = device_limit + ?".to_owned());
        numeric_binds.push(device_limit);
    }
    if let Some(plan_id) = value_i64(rewards.get("plan_id")).filter(|value| *value > 0) {
        let plan_exists = sqlx::query("SELECT id FROM v2_plan WHERE id = ? LIMIT 1")
            .bind(plan_id)
            .fetch_optional(&mut *tx)
            .await
            .ok()
            .flatten()
            .is_some();
        if !plan_exists {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_plan_not_found");
        }
        assignments.push("plan_id = ?".to_owned());
        numeric_binds.push(plan_id);
    }
    if rewards
        .get("reset_package")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        assignments.push("u = 0".to_owned());
        assignments.push("d = 0".to_owned());
    }
    if let Some(days) = value_i64(rewards.get("plan_validity_days"))
        .or_else(|| value_i64(rewards.get("expire_days")))
        .filter(|value| *value > 0)
        .map(|value| value.clamp(1, 3650))
        && state.schema.has_column("v2_user", "expired_at")
    {
        let expiry = if state.schema.is_epoch_timestamp("v2_user", "expired_at") {
            format!(
                "expired_at = UNIX_TIMESTAMP(DATE_ADD(FROM_UNIXTIME(CASE WHEN expired_at IS NULL OR expired_at < UNIX_TIMESTAMP() THEN UNIX_TIMESTAMP() ELSE expired_at END), INTERVAL {days} DAY))"
            )
        } else {
            format!(
                "expired_at = DATE_ADD(CASE WHEN expired_at IS NULL OR expired_at < CURRENT_TIMESTAMP THEN CURRENT_TIMESTAMP ELSE expired_at END, INTERVAL {days} DAY)"
            )
        };
        assignments.push(expiry);
    }
    if assignments.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_rewards_empty");
    }
    if state.schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let user_sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    let mut user_update = sqlx::query(&user_sql);
    for value in numeric_binds {
        user_update = user_update.bind(value);
    }
    if user_update
        .bind(session.user_id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_user_update_failed",
        );
    }
    let mut invite_rewards = Value::Null;
    if let (Some(inviter_id), Some(rate), Some(balance)) = (
        row_i64(&user, "invite_user_id"),
        rewards.get("invite_reward_rate").and_then(Value::as_f64),
        value_i64(rewards.get("balance")),
    ) {
        let invite_balance = ((balance as f64) * rate.clamp(0.0, 1.0)).round() as i64;
        if invite_balance > 0 {
            let update = sqlx::query("UPDATE v2_user SET balance = balance + ? WHERE id = ?")
                .bind(invite_balance)
                .bind(inviter_id)
                .execute(&mut *tx)
                .await;
            if update.is_ok() {
                invite_rewards = json!({"balance": invite_balance});
            }
        }
    }
    let code_sql = format!(
        "UPDATE v2_gift_card_code SET usage_count = usage_count + 1, user_id = ?, \
         status = CASE WHEN usage_count + 1 >= max_usage THEN 1 ELSE status END, \
         used_at = CASE WHEN usage_count + 1 >= max_usage THEN {} ELSE used_at END, {} WHERE id = ?",
        epoch_or_now(&state.schema, "v2_gift_card_code", "used_at"),
        UPDATED_AT_ASSIGNMENT_SQL
    );
    if sqlx::query(&code_sql)
        .bind(session.user_id)
        .bind(row_i64(&row, "id").unwrap_or_default())
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_code_update_failed",
        );
    }
    let usage_sql = format!(
        "INSERT INTO v2_gift_card_usage (code_id, template_id, user_id, invite_user_id, rewards_given, invite_rewards, user_level_at_use, plan_id_at_use, multiplier_applied, user_agent, created_at) VALUES (?, ?, ?, ?, ?, ?, NULL, ?, 1.00, ?, {})",
        epoch_or_now(&state.schema, "v2_gift_card_usage", "created_at")
    );
    if sqlx::query(&usage_sql)
        .bind(row_i64(&row, "id").unwrap_or_default())
        .bind(row_i64(&row, "template_id").unwrap_or_default())
        .bind(session.user_id)
        .bind(row_i64(&user, "invite_user_id"))
        .bind(serde_json::to_string(&rewards).unwrap_or_else(|_| "{}".to_owned()))
        .bind(serde_json::to_string(&invite_rewards).unwrap_or_else(|_| "null".to_owned()))
        .bind(value_i64(rewards.get("plan_id")))
        .bind("7Board")
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_usage_create_failed",
        );
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_commit_failed");
    }
    record_audit(
        &state,
        &session,
        "gift_card.redeem",
        "gift_card_code",
        row_i64(&row, "id"),
        "success",
    )
    .await;
    xboard_success(json!({
        "message": "兑换成功！",
        "rewards": rewards,
        "invite_rewards": invite_rewards,
        "template_name": row_string(&row, "template_name").unwrap_or_default(),
    }))
}

async fn user_gift_card_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GiftCardHistoryQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query.per_page.unwrap_or(15).clamp(1, 100);
    let offset = (page - 1) * per_page;
    let total = sqlx::query("SELECT COUNT(*) AS count FROM v2_gift_card_usage WHERE user_id = ?")
        .bind(session.user_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or_default();
    let sql = "SELECT u.id, u.code_id, u.template_id, u.user_id, \
               CAST(u.rewards_given AS CHAR) AS rewards_given, CAST(u.invite_rewards AS CHAR) AS invite_rewards, \
               u.multiplier_applied, u.created_at, c.code, t.name AS template_name, t.type AS template_type \
               FROM v2_gift_card_usage u JOIN v2_gift_card_code c ON c.id = u.code_id \
               JOIN v2_gift_card_template t ON t.id = u.template_id WHERE u.user_id = ? \
               ORDER BY u.id DESC LIMIT ? OFFSET ?";
    match sqlx::query(sql)
        .bind(session.user_id)
        .bind(per_page)
        .bind(offset)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => {
            let data = rows
                .iter()
                .map(|row| {
                    let code = row_string(row, "code").unwrap_or_default();
                    json!({
                        "id": json_number_or_string(row, "id"),
                        "code": format!("{}****", code.chars().take(8).collect::<String>()),
                        "template_name": row_string(row, "template_name").unwrap_or_default(),
                        "template_type": json_number_or_string(row, "template_type"),
                        "template_type_name": gift_card_type_name(row_i64(row, "template_type").unwrap_or_default()),
                        "rewards_given": gift_card_object(row, "rewards_given"),
                        "invite_rewards": gift_card_object(row, "invite_rewards"),
                        "multiplier_applied": json_number_or_string(row, "multiplier_applied"),
                        "created_at": json_number_or_string(row, "created_at"),
                    })
                })
                .collect::<Vec<_>>();
            Json(json!({
                "data": data,
                "pagination": {
                    "current_page": page,
                    "last_page": (total + per_page - 1) / per_page,
                    "per_page": per_page,
                    "total": total,
                }
            }))
            .into_response()
        }
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_history_failed",
        ),
    }
}

async fn user_gift_card_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GiftCardDetailQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(id) = query.id else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_usage_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let row = match sqlx::query(
        "SELECT u.id, u.code_id, u.template_id, u.user_id, u.invite_user_id, \
         CAST(u.rewards_given AS CHAR) AS rewards_given, CAST(u.invite_rewards AS CHAR) AS invite_rewards, \
         u.user_level_at_use, u.plan_id_at_use, u.multiplier_applied, u.notes, u.created_at, \
         c.code, t.name AS template_name, t.description AS template_description, t.type AS template_type, \
         t.icon AS template_icon, t.theme_color AS template_theme_color \
         FROM v2_gift_card_usage u JOIN v2_gift_card_code c ON c.id = u.code_id \
         JOIN v2_gift_card_template t ON t.id = u.template_id WHERE u.id = ? AND u.user_id = ? LIMIT 1",
    )
    .bind(id)
    .bind(session.user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "gift_card_usage_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_detail_failed"),
    };
    xboard_success(json!({
        "id": json_number_or_string(&row, "id"),
        "code": row_string(&row, "code").unwrap_or_default(),
        "template": {
            "name": row_string(&row, "template_name").unwrap_or_default(),
            "description": row_string(&row, "template_description").unwrap_or_default(),
            "type": json_number_or_string(&row, "template_type"),
            "type_name": gift_card_type_name(row_i64(&row, "template_type").unwrap_or_default()),
            "icon": row_string(&row, "template_icon").unwrap_or_default(),
            "theme_color": row_string(&row, "template_theme_color").unwrap_or_default(),
        },
        "rewards_given": gift_card_object(&row, "rewards_given"),
        "invite_rewards": gift_card_object(&row, "invite_rewards"),
        "invite_user": Value::Null,
        "user_level_at_use": json_number_or_string(&row, "user_level_at_use"),
        "plan_id_at_use": json_number_or_string(&row, "plan_id_at_use"),
        "multiplier_applied": json_number_or_string(&row, "multiplier_applied"),
        "notes": row_string(&row, "notes").unwrap_or_default(),
        "created_at": json_number_or_string(&row, "created_at"),
    }))
}

async fn user_gift_card_types(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_user_session(&headers, &state).await {
        return response;
    }
    xboard_success(json!({
        "types": {
            "1": "balance",
            "2": "traffic",
            "3": "plan",
            "4": "device",
            "5": "mixed",
            "99": "mystery"
        }
    }))
}

fn json_list_values(row: &MySqlRow, column: &str) -> Option<Vec<Value>> {
    let value = parse_json_column(row, column);
    match value {
        Value::Array(values) => Some(values),
        Value::String(value) => serde_json::from_str::<Value>(&value)
            .ok()
            .and_then(|parsed| parsed.as_array().cloned()),
        _ => None,
    }
}

fn period_alias(period: &str) -> String {
    match period.trim().to_ascii_lowercase().as_str() {
        "month" | "monthly" => "monthly",
        "quarter" | "quarterly" => "quarterly",
        "half_year" | "half_yearly" | "half-yearly" => "half_yearly",
        "year" | "yearly" => "yearly",
        "two_year" | "two_yearly" | "two-yearly" => "two_yearly",
        "three_year" | "three_yearly" | "three-yearly" => "three_yearly",
        "onetime" | "onetime_price" | "one_time" => "onetime",
        "reset" | "reset_traffic" => "reset_traffic",
        other => other,
    }
    .to_owned()
}

fn epoch_or_now(schema: &SchemaSnapshot, table: &str, column: &str) -> &'static str {
    if schema.is_epoch_timestamp(table, column) {
        "UNIX_TIMESTAMP()"
    } else {
        "CURRENT_TIMESTAMP"
    }
}

async fn user_invite_save(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_invite_code")
        || !schema.has_column("v2_invite_code", "user_id")
        || !schema.has_column("v2_invite_code", "code")
        || !schema.has_column("v2_invite_code", "status")
    {
        return xboard_failure(StatusCode::CONFLICT, "invite_schema_incompatible");
    }
    let limit = database_setting(pool, schema, "invite_gen_limit")
        .await
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(5)
        .clamp(1, 100);
    let active = sqlx::query(
        "SELECT COUNT(*) AS count FROM v2_invite_code WHERE user_id = ? AND status = 0",
    )
    .bind(session.user_id)
    .fetch_one(pool)
    .await
    .ok()
    .and_then(|row| row_i64(&row, "count"))
    .unwrap_or_default();
    if active >= limit {
        return xboard_failure(StatusCode::BAD_REQUEST, "invite_generation_limit_reached");
    }
    let has_created = schema.has_column("v2_invite_code", "created_at");
    let has_updated = schema.has_column("v2_invite_code", "updated_at");
    for _ in 0..5 {
        let code = Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase();
        let mut columns = vec!["user_id", "code", "status"];
        let mut values = vec!["?", "?", "0"];
        if schema.has_column("v2_invite_code", "pv") {
            columns.push("pv");
            values.push("0");
        }
        if has_created {
            columns.push("created_at");
            values.push(epoch_or_now(schema, "v2_invite_code", "created_at"));
        }
        if has_updated {
            columns.push("updated_at");
            values.push(epoch_or_now(schema, "v2_invite_code", "updated_at"));
        }
        let sql = format!(
            "INSERT INTO v2_invite_code ({}) VALUES ({})",
            columns.join(", "),
            values.join(", ")
        );
        match sqlx::query(&sql)
            .bind(session.user_id)
            .bind(&code)
            .execute(pool)
            .await
        {
            Ok(_) => return xboard_success(json!(true)),
            Err(_) => continue,
        }
    }
    xboard_failure(StatusCode::CONFLICT, "invite_code_generation_failed")
}

async fn user_invite_fetch(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_invite_code") {
        return xboard_success(json!({"codes": [], "stat": [0, 0, 0, 0, 0]}));
    }
    let code_created = if schema.has_column("v2_invite_code", "created_at") {
        "CAST(created_at AS CHAR) AS created_at"
    } else {
        "NULL AS created_at"
    };
    let code_rows = sqlx::query(&format!(
        "SELECT id, code, status, {} FROM v2_invite_code WHERE user_id = ? AND status = 0 ORDER BY id DESC LIMIT 500",
        code_created
    ))
    .bind(session.user_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let codes = code_rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id"),
                "code": row_string(row, "code"),
                "status": row_i64(row, "status").unwrap_or_default(),
                "pv": row_i64(row, "pv").unwrap_or_default(),
                "created_at": json_number_or_string(row, "created_at")
            })
        })
        .collect::<Vec<_>>();
    let registered = if schema.has_column("v2_user", "invite_user_id") {
        sqlx::query("SELECT COUNT(*) AS count FROM v2_user WHERE invite_user_id = ?")
            .bind(session.user_id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
    } else {
        0
    };
    let valid = if schema.has_table("v2_commission_log")
        && schema.has_column("v2_commission_log", "invite_user_id")
        && schema.has_column("v2_commission_log", "get_amount")
    {
        sqlx::query(
            "SELECT COALESCE(SUM(get_amount), 0) AS amount FROM v2_commission_log WHERE invite_user_id = ? AND get_amount > 0",
        )
        .bind(session.user_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "amount"))
        .unwrap_or_default()
    } else {
        0
    };
    let pending = if schema.has_table("v2_order")
        && schema.has_column("v2_order", "invite_user_id")
        && schema.has_column("v2_order", "commission_status")
        && schema.has_column("v2_order", "commission_balance")
    {
        sqlx::query(
            "SELECT COALESCE(SUM(commission_balance), 0) AS amount FROM v2_order WHERE invite_user_id = ? AND status = 3 AND commission_status = 0",
        )
        .bind(session.user_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "amount"))
        .unwrap_or_default()
    } else {
        0
    };
    let commission_rate = database_setting(pool, schema, "invite_commission")
        .await
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(10);
    let user = read_user_row(pool, schema, session.user_id)
        .await
        .ok()
        .flatten();
    let commission_rate = user
        .as_ref()
        .and_then(|row| row_i64(row, "user_commission_type"))
        .filter(|value| *value > 0)
        .unwrap_or(commission_rate);
    let available = user
        .as_ref()
        .and_then(|row| row_i64(row, "user_commission_balance"))
        .unwrap_or_default();
    xboard_success(json!({
        "codes": codes,
        "stat": [registered, valid, pending, commission_rate, available]
    }))
}

async fn user_invite_details(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<InviteQuery>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_commission_log") {
        return (StatusCode::OK, Json(json!({"data": [], "total": 0}))).into_response();
    }
    let current = query.current.unwrap_or(1).clamp(1, 10_000) as i64;
    let page_size = query.page_size.unwrap_or(10).clamp(10, 100) as i64;
    let total = sqlx::query(
        "SELECT COUNT(*) AS count FROM v2_commission_log WHERE invite_user_id = ? AND get_amount > 0",
    )
    .bind(session.user_id)
    .fetch_one(pool)
    .await
    .ok()
    .and_then(|row| row_i64(&row, "count"))
    .unwrap_or_default();
    let rows = sqlx::query(
        "SELECT id, user_id, trade_no, order_amount, get_amount, created_at, updated_at FROM v2_commission_log WHERE invite_user_id = ? AND get_amount > 0 ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
    )
    .bind(session.user_id)
    .bind(page_size)
    .bind((current - 1) * page_size)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let data = rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id"),
                "user_id": row_i64(row, "user_id"),
                "trade_no": row_string(row, "trade_no"),
                "order_amount": json_number_or_string(row, "order_amount"),
                "get_amount": json_number_or_string(row, "get_amount"),
                "created_at": json_number_or_string(row, "created_at"),
                "updated_at": json_number_or_string(row, "updated_at")
            })
        })
        .collect::<Vec<_>>();
    (StatusCode::OK, Json(json!({"data": data, "total": total}))).into_response()
}

async fn user_coupon_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let session = match require_user_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_coupon") {
        return xboard_failure(StatusCode::NOT_FOUND, "coupon_not_configured");
    }
    let Some(code) = payload
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return xboard_failure(StatusCode::UNPROCESSABLE_ENTITY, "coupon_empty");
    };
    let plan_id = payload.get("plan_id").and_then(Value::as_i64);
    let period = payload
        .get("period")
        .and_then(Value::as_str)
        .map(period_alias);
    let sql = "SELECT id, code, name, type, value, v2_coupon.show AS coupon_show, limit_use, limit_use_with_user, limit_plan_ids, limit_period, started_at, ended_at FROM v2_coupon WHERE code = ? LIMIT 1";
    let Some(row) = (match sqlx::query(sql).bind(code).fetch_optional(pool).await {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_query_failed"),
    }) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_invalid");
    };
    if row_i64(&row, "coupon_show").unwrap_or_default() == 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_invalid");
    }
    if row_i64(&row, "limit_use").is_some_and(|value| value <= 0) {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_exhausted");
    }
    let now = now_unix() as i64;
    if row_i64(&row, "started_at").is_some_and(|value| value > now)
        || row_i64(&row, "ended_at").is_some_and(|value| value > 0 && value < now)
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_expired_or_not_started");
    }
    if let Some(plan_id) = plan_id
        && let Some(ids) = json_list_values(&row, "limit_plan_ids")
        && !ids.iter().any(|value| {
            value.as_i64() == Some(plan_id) || value.as_str() == Some(&plan_id.to_string())
        })
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_plan_not_allowed");
    }
    if let Some(period) = period.as_deref()
        && let Some(periods) = json_list_values(&row, "limit_period")
        && !periods
            .iter()
            .filter_map(Value::as_str)
            .map(period_alias)
            .any(|value| value == period)
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_period_not_allowed");
    }
    if let (Some(limit), true) = (
        row_i64(&row, "limit_use_with_user"),
        state.schema.has_table("v2_order"),
    ) {
        let used = sqlx::query(
            "SELECT COUNT(*) AS count FROM v2_order WHERE coupon_id = ? AND user_id = ? AND status NOT IN (0, 2)",
        )
        .bind(row_i64(&row, "id").unwrap_or_default())
        .bind(session.user_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|item| row_i64(&item, "count"))
        .unwrap_or_default();
        if used >= limit {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_user_limit_reached");
        }
    }
    xboard_success(json!({
        "id": row_i64(&row, "id"),
        "code": row_string(&row, "code"),
        "name": row_string(&row, "name"),
        "type": row_i64(&row, "type"),
        "value": json_number_or_string(&row, "value"),
        "show": row_i64(&row, "coupon_show").unwrap_or_default() != 0,
        "limit_use": json_number_or_string(&row, "limit_use"),
        "limit_use_with_user": json_number_or_string(&row, "limit_use_with_user"),
        "limit_plan_ids": json_list_values(&row, "limit_plan_ids"),
        "limit_period": json_list_values(&row, "limit_period")
    }))
}

struct SubscriptionNode {
    fields: flash::NodeFields,
    name: String,
    host: String,
}

async fn subscription_nodes(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    user_group_id: Option<i64>,
) -> Result<Vec<SubscriptionNode>, sqlx::Error> {
    if !schema.has_table("v2_server") || !schema.has_column("v2_server", "id") {
        return Ok(Vec::new());
    }
    let sql = format!("{} ORDER BY id ASC LIMIT 2000", flash_node_sql(schema));
    let rows = sqlx::query(&sql).fetch_all(pool).await?;
    let mut nodes = Vec::with_capacity(rows.len());
    for row in rows {
        let fields = node_fields_from_row(&row);
        if !fields.enabled {
            continue;
        }
        let groups = flash_group_ids(&fields.group_ids);
        if !groups.is_empty() && !user_group_id.is_some_and(|group| groups.contains(&group)) {
            continue;
        }
        let host = row_string(&row, "node_host")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if host.is_empty() {
            continue;
        }
        nodes.push(SubscriptionNode {
            fields,
            name: row_string(&row, "node_name")
                .unwrap_or_default()
                .trim()
                .to_owned(),
            host,
        });
    }
    Ok(nodes)
}

fn url_component(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            result.push(byte as char);
        } else {
            result.push('%');
            result.push_str(&format!("{byte:02X}"));
        }
    }
    result
}

fn subscription_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

fn setting_string(settings: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        settings.get(*key).and_then(|value| match value {
            Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
            Value::Number(value) => Some(value.to_string()),
            Value::Bool(value) => Some(value.to_string()),
            _ => None,
        })
    })
}

fn nested_setting_string(
    settings: &serde_json::Map<String, Value>,
    object_keys: &[&str],
    keys: &[&str],
) -> Option<String> {
    object_keys.iter().find_map(|object_key| {
        settings
            .get(*object_key)
            .and_then(Value::as_object)
            .and_then(|object| setting_string(object, keys))
    })
}

fn query_string(parts: &[(String, String)]) -> String {
    parts
        .iter()
        .map(|(key, value)| format!("{}={}", url_component(key), url_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn base64_encode(bytes: &[u8], url_safe: bool, padding: bool) -> String {
    const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet = if url_safe { URL_SAFE } else { STANDARD };
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or_default();
        let third = chunk.get(2).copied().unwrap_or_default();
        result.push(alphabet[(first >> 2) as usize] as char);
        result.push(alphabet[((first & 0x03) << 4 | second >> 4) as usize] as char);
        if chunk.len() > 1 {
            result.push(alphabet[((second & 0x0f) << 2 | third >> 6) as usize] as char);
        } else if padding {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(alphabet[(third & 0x3f) as usize] as char);
        } else if padding {
            result.push('=');
        }
    }
    result
}

fn subscription_uri(node: &SubscriptionNode, user_uuid: &str) -> Option<String> {
    let settings = node
        .fields
        .protocol_settings
        .as_object()
        .cloned()
        .unwrap_or_default();
    let protocol = node.fields.node_type.trim().to_ascii_lowercase();
    let host = subscription_host(&node.host);
    let port = node.fields.server_port;
    if !(1..=65_535).contains(&port) {
        return None;
    }
    let name = if node.name.is_empty() {
        format!("node-{}", node.fields.id)
    } else {
        node.name.clone()
    };
    let fragment = url_component(&name);
    let server_name = setting_string(&settings, &["server_name", "sni", "host"]).or_else(|| {
        node.fields
            .cert_config
            .as_object()
            .and_then(|cert| setting_string(cert, &["domain"]))
    });
    let network =
        setting_string(&settings, &["network", "transport"]).unwrap_or_else(|| "tcp".into());
    let tls_value = setting_string(&settings, &["tls"]).unwrap_or_default();
    let tls_mode = if tls_value == "2" || settings.contains_key("reality_settings") {
        "reality"
    } else if tls_value == "1" || server_name.is_some() {
        "tls"
    } else {
        "none"
    };
    let path = nested_setting_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["path"],
    );
    let ws_host = nested_setting_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["host"],
    );
    let flow = setting_string(&settings, &["flow"]);
    let mut query = vec![("type".to_owned(), network.clone())];
    if let Some(path) = path.as_ref() {
        query.push(("path".to_owned(), path.clone()));
    }
    if let Some(host) = ws_host.as_ref() {
        query.push(("host".to_owned(), host.clone()));
    }
    if let Some(sni) = server_name.clone() {
        query.push(("sni".to_owned(), sni));
    }
    match protocol.as_str() {
        "vless" => {
            query.insert(0, ("encryption".to_owned(), "none".to_owned()));
            if tls_mode != "none" {
                query.push(("security".to_owned(), tls_mode.to_owned()));
            }
            if let Some(flow) = flow {
                query.push(("flow".to_owned(), flow));
            }
            if tls_mode == "reality" {
                if let Some(public_key) = nested_setting_string(
                    &settings,
                    &["reality_settings", "tls_settings"],
                    &["public_key", "password"],
                ) {
                    query.push(("pbk".to_owned(), public_key));
                }
                if let Some(short_id) = nested_setting_string(
                    &settings,
                    &["reality_settings", "tls_settings"],
                    &["short_id", "sid"],
                ) {
                    query.push(("sid".to_owned(), short_id));
                }
            }
            Some(format!(
                "vless://{}@{}:{}?{}#{}",
                url_component(user_uuid),
                host,
                port,
                query_string(&query),
                fragment
            ))
        }
        "vmess" => {
            let payload = json!({
                "v": "2", "ps": name, "add": node.host, "port": port.to_string(),
                "id": user_uuid, "aid": "0", "scy": setting_string(&settings, &["cipher"]).unwrap_or_else(|| "auto".into()),
                "net": network, "type": "none", "host": ws_host.clone().unwrap_or_default(),
                "path": path.clone().unwrap_or_default(), "tls": if tls_mode == "none" { "" } else { "tls" },
                "sni": server_name.unwrap_or_default()
            });
            let encoded = base64_encode(payload.to_string().as_bytes(), false, true);
            Some(format!("vmess://{encoded}"))
        }
        "trojan" => {
            let password = setting_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            if tls_mode == "none" {
                query.retain(|(key, _)| key == "type" || key == "path" || key == "host");
            }
            Some(format!(
                "trojan://{}@{}:{}?{}#{}",
                url_component(&password),
                host,
                port,
                query_string(&query),
                fragment
            ))
        }
        "shadowsocks" | "ss" => {
            let method = setting_string(&settings, &["method", "cipher"])
                .unwrap_or_else(|| "chacha20-ietf-poly1305".into());
            let password = setting_string(&settings, &["password", "secret"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let userinfo = base64_encode(format!("{method}:{password}").as_bytes(), true, false);
            Some(format!("ss://{}@{}:{}#{}", userinfo, host, port, fragment))
        }
        "hysteria2" | "hy2" => {
            let password = setting_string(&settings, &["password", "auth", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let mut hy_query = Vec::new();
            if let Some(sni) = server_name {
                hy_query.push(("sni".to_owned(), sni));
            }
            if let Some(obfs) = setting_string(&settings, &["obfs"]) {
                hy_query.push(("obfs".to_owned(), obfs));
            }
            Some(format!(
                "hysteria2://{}@{}:{}?{}#{}",
                url_component(&password),
                host,
                port,
                query_string(&hy_query),
                fragment
            ))
        }
        "hysteria" => {
            let auth = setting_string(&settings, &["auth", "password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let mut hy_query = vec![("auth".to_owned(), auth)];
            for (key, names) in [
                ("upmbps", ["up_mbps", "up"]),
                ("downmbps", ["down_mbps", "down"]),
            ] {
                if let Some(value) = setting_string(&settings, &names) {
                    hy_query.push((key.to_owned(), value));
                }
            }
            Some(format!(
                "hysteria://{}:{}?{}#{}",
                host,
                port,
                query_string(&hy_query),
                fragment
            ))
        }
        "tuic" => {
            let password = setting_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let mut tuic_query = Vec::new();
            if let Some(sni) = server_name {
                tuic_query.push(("sni".to_owned(), sni));
            }
            if let Some(value) = setting_string(&settings, &["congestion_control"]) {
                tuic_query.push(("congestion_control".to_owned(), value));
            }
            Some(format!(
                "tuic://{}:{}@{}:{}?{}#{}",
                url_component(user_uuid),
                url_component(&password),
                host,
                port,
                query_string(&tuic_query),
                fragment
            ))
        }
        "anytls" => {
            let password = setting_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            Some(format!(
                "anytls://{}@{}:{}?{}#{}",
                url_component(&password),
                host,
                port,
                query_string(&query),
                fragment
            ))
        }
        "naive" | "naiveproxy" => {
            let username = setting_string(&settings, &["username", "user"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let password =
                setting_string(&settings, &["password"]).unwrap_or_else(|| user_uuid.to_owned());
            Some(format!(
                "naive+https://{}:{}@{}:{}/?{}#{}",
                url_component(&username),
                url_component(&password),
                host,
                port,
                query_string(&query),
                fragment
            ))
        }
        _ => None,
    }
}

async fn client_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ClientSubscribeQuery>,
) -> Response {
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_user") || !state.schema.has_column("v2_user", "token") {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "subscription_schema_incompatible",
        );
    }
    let row = if let Some(client_token) = query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let sql = format!(
            "{} WHERE token = ? LIMIT 1",
            user_projection_sql(&state.schema)
        );
        match sqlx::query(&sql)
            .bind(client_token)
            .fetch_optional(pool)
            .await
        {
            Ok(row) => row,
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "subscription_user_query_failed",
                );
            }
        }
    } else {
        let session = match require_user_session(&headers, &state).await {
            Ok(session) => session,
            Err(response) => return response,
        };
        match read_user_row(pool, &state.schema, session.user_id).await {
            Ok(row) => row,
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "subscription_user_query_failed",
                );
            }
        }
    };
    let Some(row) = row else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid subscription token");
    };
    if row_i64(&row, "user_banned").unwrap_or_default() != 0 {
        return api_error(StatusCode::FORBIDDEN, "user_banned");
    }
    let now = now_unix() as i64;
    if let Some(expired) = row_i64(&row, "user_expired_at")
        && expired > 0
        && expired <= now
    {
        return api_error(StatusCode::FORBIDDEN, "subscription_expired");
    }
    let user_uuid = row_string(&row, "user_uuid").unwrap_or_default();
    if user_uuid.is_empty() {
        return api_error(StatusCode::CONFLICT, "user_uuid_missing");
    }
    let nodes = match subscription_nodes(pool, &state.schema, row_i64(&row, "user_group_id")).await
    {
        Ok(nodes) => nodes,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "subscription_node_query_failed",
            );
        }
    };
    let uris = nodes
        .iter()
        .filter_map(|node| subscription_uri(node, &user_uuid))
        .collect::<Vec<_>>();
    let raw = uris.join("\n");
    let target = query
        .target
        .as_deref()
        .unwrap_or("base64")
        .to_ascii_lowercase();
    let (content_type, body) = match target.as_str() {
        "raw" | "text" => ("text/plain; charset=utf-8", raw.clone()),
        "json" => (
            "application/json; charset=utf-8",
            serde_json::to_string(&uris).unwrap_or_else(|_| "[]".to_owned()),
        ),
        _ => (
            "text/plain; charset=utf-8",
            base64_encode(raw.as_bytes(), false, true),
        ),
    };
    let body_etag = hex_digest(body.as_bytes());
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Some(token) = row_string(&row, "user_token") {
        let upload = row_i64(&row, "user_u").unwrap_or_default().max(0);
        let download = row_i64(&row, "user_d").unwrap_or_default().max(0);
        let total = row_i64(&row, "user_transfer_enable")
            .unwrap_or_default()
            .max(0);
        let expire = row_i64(&row, "user_expired_at").unwrap_or_default().max(0);
        if let Ok(value) = HeaderValue::from_str(&format!(
            "upload={upload}; download={download}; total={total}; expire={expire}"
        )) {
            response
                .headers_mut()
                .insert("subscription-userinfo", value);
        }
        if let Ok(value) =
            HeaderValue::from_str(&format!("attachment; filename=7board-{token}.txt"))
        {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
    }
    response
        .headers_mut()
        .insert("profile-update-interval", HeaderValue::from_static("6"));
    if let Ok(value) = HeaderValue::from_str(&format!("\"{body_etag}\"")) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

async fn count_table(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    table: &str,
) -> Result<i64, sqlx::Error> {
    if !matches!(
        table,
        "v2_server"
            | "v2_user"
            | "v2_order"
            | "v2_server_stat"
            | "v2_stat_server"
            | "v2_server_machine"
            | "v2_server_machine_load_history"
    ) {
        return Ok(0);
    }
    if !schema.has_table(table) {
        return Ok(0);
    }
    let sql = format!("SELECT CAST(COUNT(*) AS SIGNED) AS count FROM `{table}`");
    let row = sqlx::query(&sql).fetch_one(pool).await?;
    Ok(row.try_get("count").unwrap_or_default())
}

async fn admin_summary(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "mysql shadow reader is not ready",
        );
    };
    let nodes = match count_table(pool, &state.schema, "v2_server").await {
        Ok(value) => value,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "summary query failed"),
    };
    let users = match count_table(pool, &state.schema, "v2_user").await {
        Ok(value) => value,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "summary query failed"),
    };
    let orders = match count_table(pool, &state.schema, "v2_order").await {
        Ok(value) => value,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "summary query failed"),
    };
    let load_history =
        match count_table(pool, &state.schema, "v2_server_machine_load_history").await {
            Ok(value) => value,
            Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "summary query failed"),
        };
    Json(SummaryResponse {
        database_site: state.db_site.to_string(),
        read_only: read_only(&state),
        nodes,
        users,
        orders,
        load_history,
        write_enabled: state.write_enabled,
    })
    .into_response()
}

async fn admin_capabilities(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let schema = &state.schema;
    let runtime_members = state.runtime.read().await.runtime_member_count(now_unix());
    Json(json!({
        "database_site": state.db_site.as_ref(),
        "database_mode": state.db_mode.as_ref(),
        "database_connected": state.db.is_some(),
        "read_only": read_only(&state),
        "write_enabled": state.write_enabled,
        "schema_checked_at": schema.checked_at,
        "schema_error": schema.error,
        "features": {
            "dashboard": {"read": state.db.is_some(), "write": false},
            "nodes": {"read": schema.has_table("v2_server"), "write": state.write_enabled && schema.has_table("v2_server"), "bulk": state.write_enabled && schema.has_column("v2_server", "enabled"), "reorder": state.write_enabled && schema.has_column("v2_server", "sort")},
            "node_config": {"read": schema.has_table("v2_server"), "write": state.write_enabled && schema.has_table("v2_server"), "reason": "protocol and certificate patches are validated, secret values are reference-only and runtime activation remains owned by 7Node"},
            "users": {"read": schema.has_table("v2_user"), "write": state.write_enabled && schema.has_column("v2_user", "banned")},
            "orders": {"read": schema.has_table("v2_order"), "write": state.write_enabled && schema.has_table("v2_order"), "reason": "manual/admin and zero-amount lifecycle transitions are guarded; external provider callbacks remain disabled until verified"},
            "plans": {"read": schema.has_table("v2_plan"), "write": state.write_enabled && schema.has_table("v2_plan"), "reason": "guarded plan CRUD and sort preserve optimistic updated_at checks"},
            "subscriptions": {"read": schema.has_table("v2_user"), "write": state.write_enabled && schema.has_table("v2_order"), "reason": "entitlements activate only through locked order transitions or explicit user status writes"},
            "traffic": {"read": schema.has_table("v2_server_stat") || schema.has_table("v2_stat_server"), "write": state.write_enabled, "reason": "runtime protocol reports are supplied by 7Node; durable user counters require guarded mysql-write"},
            "multi_vps_fabric": {
                "read": schema.has_table("v2_server"),
                "runtime_members": runtime_members,
                "mapping_source": logical_id_source(schema),
                "lease_seconds": fabric::RUNTIME_LEASE_SECONDS,
                "traffic_receipts": state.traffic_receipts_persistent,
                "traffic_receipt_store": if state.traffic_receipts_persistent { "mysql" } else { "bounded_memory" },
                "write": false,
                "reason": if state.traffic_receipts_persistent { "runtime reports and restart-safe receipts are enabled" } else { "runtime reports use a bounded process cache until the receipt table is migrated" }
            },
            "audit": {"read": true, "write": true, "persistence": state.audit_persistence.as_ref()}
        }
    }))
    .into_response()
}

async fn admin_schema(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    Json(json!({
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state),
        "checked_at": state.schema.checked_at,
        "tables": state.schema.tables,
        "error": state.schema.error
    }))
    .into_response()
}

async fn admin_audit(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let audit = state.audit.read().await;
    let entries: Vec<AuditEntry> = audit.iter().rev().cloned().collect();
    Json(json!({
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state),
        "persistence": state.audit_persistence.as_ref(),
        "count": entries.len(),
        "entries": entries
    }))
    .into_response()
}

async fn admin_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "mysql shadow reader is not ready",
        );
    };
    let limit = query.limit.unwrap_or(200).clamp(1, 500) as i64;
    let cursor = query.cursor.unwrap_or(0);
    let mut sql = node_select_sql(&state.schema);
    sql.push_str(" WHERE id > ?");
    let search = query.q.as_ref().map(|value| value.trim()).filter(|value| {
        !value.is_empty()
            && state.schema.has_column("v2_server", "name")
            && state.schema.has_column("v2_server", "host")
    });
    if search.is_some() {
        sql.push_str(" AND (name LIKE ? OR host LIKE ?)");
    }
    if query.enabled.is_some() && state.schema.has_column("v2_server", "enabled") {
        sql.push_str(" AND enabled = ?");
    }
    if query.shown.is_some() && state.schema.has_column("v2_server", "show") {
        sql.push_str(" AND `show` = ?");
    }
    let node_type = query
        .node_type
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty() && state.schema.has_column("v2_server", "type"));
    if node_type.is_some() {
        sql.push_str(" AND type = ?");
    }
    sql.push_str(" ORDER BY id ASC LIMIT ?");
    let mut statement = sqlx::query(&sql).bind(cursor);
    if let Some(search) = search {
        let search = format!("%{search}%");
        statement = statement.bind(search.clone()).bind(search);
    }
    if let Some(enabled) = query
        .enabled
        .filter(|_| state.schema.has_column("v2_server", "enabled"))
    {
        statement = statement.bind(enabled);
    }
    if let Some(shown) = query
        .shown
        .filter(|_| state.schema.has_column("v2_server", "show"))
    {
        statement = statement.bind(shown);
    }
    if let Some(node_type) = node_type {
        statement = statement.bind(node_type);
    }
    let rows = match statement.bind(limit).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "node query failed"),
    };

    let mut nodes = Vec::with_capacity(rows.len());
    for row in rows {
        nodes.push(node_row_from_row(&row, logical_id_source(&state.schema)));
    }
    let next_cursor = if nodes.len() == limit as usize {
        nodes.last().map(|node| node.id)
    } else {
        None
    };
    Json(NodesResponse {
        database_site: state.db_site.to_string(),
        read_only: read_only(&state),
        count: nodes.len(),
        next_cursor,
        nodes,
    })
    .into_response()
}

async fn admin_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "mysql shadow reader is not ready",
        );
    };
    match read_node(pool, &state.schema, id).await {
        Ok(Some(node)) => {
            let config = match read_node_config(pool, &state.schema, id).await {
                Ok(config) => config,
                Err(_) => {
                    return api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "node config query failed",
                    );
                }
            };
            Json(NodeDetailResponse {
                database_site: state.db_site.to_string(),
                read_only: read_only(&state),
                node,
                config,
                fields_present: [
                    "mcid",
                    "machine_id",
                    "parent_id",
                    "server_id",
                    "type",
                    "name",
                    "host",
                    "port",
                    "server_port",
                    "enabled",
                    "show",
                    "sort",
                    "updated_at",
                    "protocol_settings",
                    "custom_outbounds",
                    "custom_routes",
                    "cert_config",
                    "group_ids",
                ]
                .into_iter()
                .filter(|field| state.schema.has_column("v2_server", field))
                .map(ToOwned::to_owned)
                .collect(),
                sensitive_fields_hidden: true,
            })
            .into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "node_not_found"),
        Err(_) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "node query failed"),
    }
}

async fn admin_node_patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(payload): Json<NodePatchRequest>,
) -> Response {
    let Ok(actor) = require_session(&headers, &state).await else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    if !state.write_enabled {
        record_audit(
            &state,
            &actor,
            "node.patch",
            "node",
            Some(id),
            "rejected_read_only",
        )
        .await;
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let config_requested = payload.node_type.is_some()
        || payload.protocol_settings_patch.is_some()
        || payload.cert_config_patch.is_some()
        || payload.custom_outbounds.is_some()
        || payload.custom_routes.is_some()
        || payload.group_ids.is_some();
    let current_config_row = if config_requested {
        let sql = format!("{} WHERE id = ? LIMIT 1", flash_node_sql(&state.schema));
        match sqlx::query(&sql).bind(id).fetch_optional(pool).await {
            Ok(Some(row)) => Some(row),
            Ok(None) => return api_error(StatusCode::NOT_FOUND, "node_not_found"),
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "node config query failed",
                );
            }
        }
    } else {
        None
    };
    let current_fields = current_config_row.as_ref().map(node_fields_from_row);
    let expected_updated_unix = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    let mut assignments = Vec::new();
    enum BindValue {
        Text(String),
        NullableText(Option<String>),
        Number(i64),
        Flag(bool),
    }
    let mut binds = Vec::new();
    if let Some(value) = payload.node_type {
        if !state.schema.has_column("v2_server", "type") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_type");
        }
        match validate_node_type(&value) {
            Ok(value) => {
                assignments.push("`type` = ?");
                binds.push(BindValue::Text(value));
            }
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
    if let Some(value) = payload.name {
        if !state.schema.has_column("v2_server", "name") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_name");
        }
        match validate_text(&value, "name", 255) {
            Ok(value) => {
                assignments.push("`name` = ?");
                binds.push(BindValue::Text(value));
            }
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
    if let Some(value) = payload.host {
        if !state.schema.has_column("v2_server", "host") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_host");
        }
        match validate_text(&value, "host", 255) {
            Ok(value) => {
                assignments.push("`host` = ?");
                binds.push(BindValue::Text(value));
            }
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
    if let Some(value) = payload.port {
        if !state.schema.has_column("v2_server", "port") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_port");
        }
        match validate_port(value, "port") {
            Ok(value) => {
                assignments.push("`port` = ?");
                binds.push(BindValue::Number(value));
            }
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
    if let Some(value) = payload.server_port {
        if !state.schema.has_column("v2_server", "server_port") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_server_port");
        }
        match validate_port(value, "server_port") {
            Ok(value) => {
                assignments.push("`server_port` = ?");
                binds.push(BindValue::Number(value));
            }
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
    if let Some(value) = payload.enabled {
        if !state.schema.has_column("v2_server", "enabled") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_enabled");
        }
        assignments.push("`enabled` = ?");
        binds.push(BindValue::Flag(value));
    }
    if let Some(value) = payload.shown {
        if !state.schema.has_column("v2_server", "show") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_show");
        }
        assignments.push("`show` = ?");
        binds.push(BindValue::Flag(value));
    }
    if let Some(value) = payload.sort {
        if !state.schema.has_column("v2_server", "sort") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_sort");
        }
        if !(-1_000_000..=1_000_000).contains(&value) {
            return api_error(StatusCode::BAD_REQUEST, "sort_out_of_range");
        }
        assignments.push("`sort` = ?");
        binds.push(BindValue::Number(value));
    }
    if let Some(patch) = payload.protocol_settings_patch {
        if !state.schema.has_column("v2_server", "protocol_settings") {
            return api_error(
                StatusCode::CONFLICT,
                "schema_missing_v2_server_protocol_settings",
            );
        }
        let current = current_fields
            .as_ref()
            .map(|fields| fields.protocol_settings.clone())
            .unwrap_or_else(|| Value::Object(Default::default()));
        let merged = match merge_config_patch(current, patch, "protocol_settings") {
            Ok(value) => value,
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        };
        assignments.push("`protocol_settings` = ?");
        binds.push(BindValue::Text(
            serde_json::to_string(&merged).unwrap_or_else(|_| "{}".to_owned()),
        ));
    }
    if let Some(patch) = payload.cert_config_patch {
        if !state.schema.has_column("v2_server", "cert_config") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_cert_config");
        }
        let current = current_fields
            .as_ref()
            .map(|fields| fields.cert_config.clone())
            .unwrap_or(Value::Null);
        let merged = match merge_config_patch(current, patch, "cert_config") {
            Ok(value) => value,
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        };
        assignments.push("`cert_config` = ?");
        binds.push(BindValue::NullableText((!merged.is_null()).then(|| {
            serde_json::to_string(&merged).unwrap_or_else(|_| "{}".to_owned())
        })));
    }
    for (value, column, field) in [
        (
            payload.custom_outbounds,
            "custom_outbounds",
            "custom_outbounds",
        ),
        (payload.custom_routes, "custom_routes", "custom_routes"),
    ] {
        if let Some(value) = value {
            if !state.schema.has_column("v2_server", column) {
                return api_error_owned(
                    StatusCode::CONFLICT,
                    format!("schema_missing_v2_server_{column}"),
                );
            }
            let serialized = match validate_json_array(value, field) {
                Ok(value) => value,
                Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
            };
            assignments.push(match column {
                "custom_outbounds" => "`custom_outbounds` = ?",
                _ => "`custom_routes` = ?",
            });
            binds.push(BindValue::Text(serialized));
        }
    }
    if let Some(value) = payload.group_ids {
        if !state.schema.has_column("v2_server", "group_ids") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_group_ids");
        }
        let serialized = match validate_group_ids(value) {
            Ok(value) => value,
            Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
        };
        assignments.push("`group_ids` = ?");
        binds.push(BindValue::Text(serialized));
    }
    if assignments.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "empty_node_patch");
    }
    if let Some(response) = claim_idempotency(&state, &headers, actor.user_id).await {
        return response;
    }
    let has_updated_at = state.schema.has_column("v2_server", "updated_at");
    if has_updated_at {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL);
    }
    let mut sql = format!(
        "UPDATE v2_server SET {} WHERE id = ?",
        assignments.join(", ")
    );
    if expected_updated_unix.is_some() && has_updated_at {
        sql.push_str(" AND ");
        sql.push_str(UPDATED_AT_UNIX_SQL);
        sql.push_str(" = ?");
    }
    let mut query = sqlx::query(&sql);
    for bind in binds {
        query = match bind {
            BindValue::Text(value) => query.bind(value),
            BindValue::NullableText(value) => query.bind(value),
            BindValue::Number(value) => query.bind(value),
            BindValue::Flag(value) => query.bind(value),
        };
    }
    query = query.bind(id);
    if has_updated_at && let Some(expected) = expected_updated_unix {
        query = query.bind(expected);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            record_audit(&state, &actor, "node.patch", "node", Some(id), "failed").await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "node_update_failed");
        }
    };
    if result.rows_affected() == 0 {
        let outcome = if read_node(pool, &state.schema, id)
            .await
            .ok()
            .flatten()
            .is_some()
        {
            "conflict"
        } else {
            "not_found"
        };
        record_audit(&state, &actor, "node.patch", "node", Some(id), outcome).await;
        return api_error_owned(
            if outcome == "conflict" {
                StatusCode::CONFLICT
            } else {
                StatusCode::NOT_FOUND
            },
            outcome,
        );
    }
    record_audit(&state, &actor, "node.patch", "node", Some(id), "success").await;
    let _ = state
        .admin_events
        .send(json!({"type":"node_change","node_id":id,"reason":"admin_patch"}).to_string());
    match read_node(pool, &state.schema, id).await {
        Ok(Some(node)) => {
            let config = match read_node_config(pool, &state.schema, id).await {
                Ok(config) => config,
                Err(_) => {
                    return api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "node config query failed",
                    );
                }
            };
            Json(NodeDetailResponse {
                database_site: state.db_site.to_string(),
                read_only: read_only(&state),
                node,
                config,
                fields_present: Vec::new(),
                sensitive_fields_hidden: true,
            })
            .into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "node_not_found_after_update"),
        Err(_) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "node_query_failed_after_update",
        ),
    }
}

async fn admin_nodes_bulk(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeBulkRequest>,
) -> Response {
    let Ok(actor) = require_session(&headers, &state).await else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    if !state.write_enabled {
        record_audit(
            &state,
            &actor,
            "node.bulk",
            "node",
            None,
            "rejected_read_only",
        )
        .await;
        return write_disabled_response(&state);
    }
    if payload.ids.is_empty() || payload.ids.len() > 500 {
        return api_error(
            StatusCode::BAD_REQUEST,
            "bulk_ids_must_contain_1_to_500_items",
        );
    }
    if payload.enabled.is_some() == payload.shown.is_some() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "bulk_requires_exactly_one_supported_field",
        );
    }
    let mut ids = payload.ids;
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > 500 || ids.iter().any(|id| *id <= 0) {
        return api_error(StatusCode::BAD_REQUEST, "bulk_ids_are_invalid");
    }
    let (column, value) = if let Some(value) = payload.enabled {
        ("enabled", value)
    } else {
        ("show", payload.shown.unwrap_or(false))
    };
    if !state.schema.has_column("v2_server", column) {
        return api_error_owned(
            StatusCode::CONFLICT,
            format!("schema_missing_v2_server_{column}"),
        );
    }
    if let Some(response) = claim_idempotency(&state, &headers, actor.user_id).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let updated_clause = if state.schema.has_column("v2_server", "updated_at") {
        format!(", {UPDATED_AT_ASSIGNMENT_SQL}")
    } else {
        String::new()
    };
    let sql =
        format!("UPDATE v2_server SET `{column}` = ?{updated_clause} WHERE id IN ({placeholders})");
    let mut query = sqlx::query(&sql).bind(value);
    for id in &ids {
        query = query.bind(*id);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            record_audit(&state, &actor, "node.bulk", "node", None, "failed").await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "node_bulk_update_failed");
        }
    };
    record_audit(&state, &actor, "node.bulk", "node", None, "success").await;
    let _ = state.admin_events.send(
        json!({"type":"node_change","reason":"admin_bulk","affected":result.rows_affected()})
            .to_string(),
    );
    Json(json!({
        "ok": true,
        "requested": ids.len(),
        "updated": result.rows_affected(),
        "read_only": read_only(&state)
    }))
    .into_response()
}

async fn admin_nodes_reorder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeReorderRequest>,
) -> Response {
    let Ok(actor) = require_session(&headers, &state).await else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    if !state.write_enabled {
        record_audit(
            &state,
            &actor,
            "node.reorder",
            "node",
            Some(payload.id),
            "rejected_read_only",
        )
        .await;
        return write_disabled_response(&state);
    }
    if payload.id <= 0
        || payload.before_id.is_some() == payload.after_id.is_some()
        || payload.before_id == Some(payload.id)
        || payload.after_id == Some(payload.id)
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "reorder_requires_one_distinct_anchor",
        );
    }
    if !state.schema.has_column("v2_server", "sort") {
        return api_error(StatusCode::CONFLICT, "schema_missing_v2_server_sort");
    }
    let expected_updated_unix = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    if let Some(response) = claim_idempotency(&state, &headers, actor.user_id).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "reorder_transaction_failed",
            );
        }
    };
    let target_sql = if state.schema.has_column("v2_server", "updated_at") {
        format!(
            "SELECT sort, {UPDATED_AT_UNIX_SQL} AS updated_unix FROM v2_server WHERE id = ? FOR UPDATE"
        )
    } else {
        "SELECT sort, NULL AS updated_unix FROM v2_server WHERE id = ? FOR UPDATE".to_owned()
    };
    let target = match sqlx::query(&target_sql)
        .bind(payload.id)
        .fetch_optional(&mut *transaction)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "node_not_found"),
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "reorder_target_query_failed",
            );
        }
    };
    if let Some(expected) = expected_updated_unix
        && target
            .try_get::<Option<i64>, _>("updated_unix")
            .unwrap_or_default()
            != Some(expected)
    {
        record_audit(
            &state,
            &actor,
            "node.reorder",
            "node",
            Some(payload.id),
            "conflict",
        )
        .await;
        return api_error(StatusCode::CONFLICT, "node_version_conflict");
    }
    let anchor_id = payload.before_id.or(payload.after_id).unwrap_or_default();
    let anchor = match sqlx::query("SELECT sort FROM v2_server WHERE id = ? FOR UPDATE")
        .bind(anchor_id)
        .fetch_optional(&mut *transaction)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "reorder_anchor_not_found"),
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "reorder_anchor_query_failed",
            );
        }
    };
    let anchor_sort = anchor.try_get::<i64, _>("sort").unwrap_or_default();
    let new_sort = if payload.before_id.is_some() {
        anchor_sort.saturating_sub(1)
    } else {
        anchor_sort.saturating_add(1)
    };
    let updated_clause = if state.schema.has_column("v2_server", "updated_at") {
        format!(", {UPDATED_AT_ASSIGNMENT_SQL}")
    } else {
        String::new()
    };
    let sql = format!("UPDATE v2_server SET `sort` = ?{updated_clause} WHERE id = ?");
    if sqlx::query(&sql)
        .bind(new_sort)
        .bind(payload.id)
        .execute(&mut *transaction)
        .await
        .is_err()
    {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "reorder_update_failed");
    }
    if transaction.commit().await.is_err() {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "reorder_commit_failed");
    }
    record_audit(
        &state,
        &actor,
        "node.reorder",
        "node",
        Some(payload.id),
        "success",
    )
    .await;
    let _ = state.admin_events.send(
        json!({"type":"node_change","node_id":payload.id,"reason":"admin_reorder"}).to_string(),
    );
    Json(json!({"ok":true,"node_id":payload.id,"sort":new_sort,"read_only":read_only(&state)}))
        .into_response()
}

async fn admin_node_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let audit = state.audit.read().await;
    let entries: Vec<AuditEntry> = audit
        .iter()
        .filter(|entry| entry.resource == "node" && entry.resource_id == Some(id))
        .rev()
        .cloned()
        .collect();
    Json(json!({
        "database_site": state.db_site.as_ref(),
        "node_id": id,
        "persistence": state.audit_persistence.as_ref(),
        "count": entries.len(),
        "entries": entries
    }))
    .into_response()
}

async fn admin_user_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(payload): Json<UserStatusPatch>,
) -> Response {
    let Ok(actor) = require_session(&headers, &state).await else {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    };
    if !state.write_enabled {
        record_audit(
            &state,
            &actor,
            "user.status",
            "user",
            Some(id),
            "rejected_read_only",
        )
        .await;
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let expected_updated_unix = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    let mut assignments = Vec::new();
    enum UserBind {
        Number(i64),
        Date(Option<i64>),
    }
    let mut binds = Vec::new();
    if let Some(value) = payload.banned {
        if !state.schema.has_column("v2_user", "banned") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_user_banned");
        }
        assignments.push("`banned` = ?");
        binds.push(UserBind::Number(i64::from(value)));
    }
    if payload.expired_unix.is_some() {
        if !state.schema.has_column("v2_user", "expired_at") {
            return api_error(StatusCode::CONFLICT, "schema_missing_v2_user_expired_at");
        }
        let expired_assignment = if state.schema.is_epoch_timestamp("v2_user", "expired_at") {
            "`expired_at` = ?"
        } else {
            "`expired_at` = FROM_UNIXTIME(?)"
        };
        assignments.push(expired_assignment);
        binds.push(UserBind::Date(payload.expired_unix));
    }
    if assignments.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "empty_user_status_patch");
    }
    if let Some(response) = claim_idempotency(&state, &headers, actor.user_id).await {
        return response;
    }
    let has_updated_at = state.schema.has_column("v2_user", "updated_at");
    if has_updated_at {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL);
    }
    let mut sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    if expected_updated_unix.is_some() && has_updated_at {
        sql.push_str(" AND ");
        sql.push_str(UPDATED_AT_UNIX_SQL);
        sql.push_str(" = ?");
    }
    let mut query = sqlx::query(&sql);
    for bind in binds {
        query = match bind {
            UserBind::Number(value) => query.bind(value),
            UserBind::Date(value) => query.bind(value),
        };
    }
    query = query.bind(id);
    if has_updated_at && let Some(expected) = expected_updated_unix {
        query = query.bind(expected);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            record_audit(&state, &actor, "user.status", "user", Some(id), "failed").await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "user_update_failed");
        }
    };
    if result.rows_affected() == 0 {
        record_audit(
            &state,
            &actor,
            "user.status",
            "user",
            Some(id),
            "not_found_or_conflict",
        )
        .await;
        return api_error(StatusCode::CONFLICT, "user_not_found_or_conflict");
    }
    record_audit(&state, &actor, "user.status", "user", Some(id), "success").await;
    Json(json!({"ok":true,"user_id":id,"read_only":read_only(&state)})).into_response()
}

async fn admin_user_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminUserUpdateRequest>,
) -> Response {
    enum UserBind {
        Number(i64),
        Decimal(f64),
    }

    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(id) = payload.id else {
        return xboard_failure(StatusCode::BAD_REQUEST, "user_id_required");
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_user") {
        return xboard_failure(StatusCode::CONFLICT, "user_schema_incompatible");
    }
    let expected = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    let mut assignments = Vec::<String>::new();
    let mut binds = Vec::<UserBind>::new();
    for (column, value) in [
        ("plan_id", payload.plan_id),
        ("group_id", payload.group_id),
        ("transfer_enable", payload.transfer_enable),
        ("speed_limit", payload.speed_limit),
        ("device_limit", payload.device_limit),
        ("balance", payload.balance),
        ("commission_balance", payload.commission_balance),
        ("commission_type", payload.commission_type),
    ] {
        if let Some(value) = value {
            if value < 0
                && matches!(
                    column,
                    "plan_id" | "group_id" | "transfer_enable" | "speed_limit" | "device_limit"
                )
            {
                return xboard_failure(StatusCode::BAD_REQUEST, "user_numeric_field_invalid");
            }
            if !state.schema.has_column("v2_user", column) {
                return xboard_failure(StatusCode::CONFLICT, "user_field_not_supported");
            }
            assignments.push(format!("{column} = ?"));
            binds.push(UserBind::Number(value));
        }
    }
    if let Some(value) = payload.banned {
        if !state.schema.has_column("v2_user", "banned") {
            return xboard_failure(StatusCode::CONFLICT, "user_field_not_supported");
        }
        assignments.push("`banned` = ?".to_owned());
        binds.push(UserBind::Number(i64::from(value)));
    }
    if let Some(value) = payload.expired_unix {
        if !state.schema.has_column("v2_user", "expired_at") {
            return xboard_failure(StatusCode::CONFLICT, "user_field_not_supported");
        }
        if value < 0 {
            return xboard_failure(StatusCode::BAD_REQUEST, "expired_unix_invalid");
        }
        if state.schema.is_epoch_timestamp("v2_user", "expired_at") {
            assignments.push("`expired_at` = ?".to_owned());
        } else {
            assignments.push("`expired_at` = FROM_UNIXTIME(?)".to_owned());
        }
        binds.push(UserBind::Number(value));
    }
    for (column, value) in [
        ("discount", payload.discount),
        ("commission_rate", payload.commission_rate),
    ] {
        if let Some(value) = value {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return xboard_failure(StatusCode::BAD_REQUEST, "user_percent_field_invalid");
            }
            if !state.schema.has_column("v2_user", column) {
                return xboard_failure(StatusCode::CONFLICT, "user_field_not_supported");
            }
            assignments.push(format!("{column} = ?"));
            binds.push(UserBind::Decimal(value));
        }
    }
    if assignments.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "empty_user_update");
    }
    if let Some(response) = claim_idempotency(&state, &headers, actor.user_id).await {
        return response;
    }
    let has_updated_at = state.schema.has_column("v2_user", "updated_at");
    if has_updated_at {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let mut sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    if expected.is_some() && has_updated_at {
        sql.push_str(" AND ");
        sql.push_str(UPDATED_AT_UNIX_SQL);
        sql.push_str(" = ?");
    }
    let mut query = sqlx::query(&sql);
    for bind in binds {
        query = match bind {
            UserBind::Number(value) => query.bind(value),
            UserBind::Decimal(value) => query.bind(value),
        };
    }
    query = query.bind(id);
    if has_updated_at && let Some(expected) = expected {
        query = query.bind(expected);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            record_audit(&state, &actor, "user.update", "user", Some(id), "failed").await;
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_update_failed");
        }
    };
    if result.rows_affected() == 0 {
        record_audit(
            &state,
            &actor,
            "user.update",
            "user",
            Some(id),
            "not_found_or_conflict",
        )
        .await;
        return xboard_failure(StatusCode::CONFLICT, "user_not_found_or_conflict");
    }
    record_audit(&state, &actor, "user.update", "user", Some(id), "success").await;
    xboard_success(json!({"user_id": id, "read_only": read_only(&state)}))
}

async fn admin_user_update_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(mut payload): Json<AdminUserUpdateRequest>,
) -> Response {
    payload.id = Some(id);
    admin_user_update(State(state), headers, Json(payload)).await
}

async fn admin_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Response {
    admin_resource(&state, &headers, "users", query).await
}

async fn admin_subscriptions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Response {
    admin_resource(&state, &headers, "subscriptions", query).await
}

async fn admin_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Response {
    admin_resource(&state, &headers, "orders", query).await
}

async fn admin_plans(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ResourceQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match fetch_plans(pool, &state.schema, false).await {
        Ok(mut plans) => {
            let cursor = query.cursor.unwrap_or(0);
            if cursor > 0 {
                plans.retain(|plan| {
                    plan.get("id").and_then(Value::as_i64).unwrap_or_default() > cursor
                });
            }
            let limit = query.limit.unwrap_or(100).clamp(1, 500) as usize;
            let next_cursor = if plans.len() > limit {
                plans.truncate(limit);
                plans
                    .last()
                    .and_then(|plan| plan.get("id"))
                    .and_then(Value::as_i64)
            } else {
                None
            };
            let count = plans.len();
            xboard_success(json!({
                "items": plans,
                "count": count,
                "next_cursor": next_cursor,
                "database_site": state.db_site.as_ref(),
                "read_only": read_only(&state)
            }))
        }
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_query_failed"),
    }
}

async fn admin_plan_fetch_v2(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match fetch_plans(pool, &state.schema, false).await {
        Ok(plans) => xboard_success(json!(plans)),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_query_failed"),
    }
}

async fn admin_plan_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    admin_plan_fetch_v2(State(state), headers).await
}

fn admin_plan_prices(payload: &AdminPlanSaveRequest) -> Option<String> {
    payload
        .prices
        .as_ref()
        .and_then(|prices| serde_json::to_string(prices).ok())
}

async fn admin_plan_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminPlanSaveRequest>,
) -> Response {
    enum PlanBind {
        Number(i64),
        Text(String),
    }

    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_plan") || !schema.has_column("v2_plan", "id") {
        return xboard_failure(StatusCode::CONFLICT, "plan_schema_incompatible");
    }

    let mut assignments = Vec::<String>::new();
    let mut binds = Vec::<PlanBind>::new();
    if let Some(name) = payload.name.as_deref() {
        let name = match validate_text(name, "name", 255) {
            Ok(value) => value,
            Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "plan_name_invalid"),
        };
        assignments.push("name = ?".to_owned());
        binds.push(PlanBind::Text(name));
    }
    for (column, value) in [
        ("group_id", payload.group_id),
        ("transfer_enable", payload.transfer_enable),
        ("sort", payload.sort),
        ("speed_limit", payload.speed_limit),
        ("device_limit", payload.device_limit),
        ("capacity_limit", payload.capacity_limit),
        ("reset_traffic_method", payload.reset_traffic_method),
    ] {
        if let Some(value) = value {
            if !schema.has_column("v2_plan", column) {
                return xboard_failure(StatusCode::CONFLICT, "plan_field_not_supported");
            }
            assignments.push(format!("{column} = ?"));
            binds.push(PlanBind::Number(value));
        }
    }
    for (column, value) in [
        ("sell", payload.sell),
        ("show", payload.show),
        ("renew", payload.renew),
    ] {
        if let Some(value) = value {
            if !schema.has_column("v2_plan", column) {
                return xboard_failure(StatusCode::CONFLICT, "plan_field_not_supported");
            }
            let column = if column == "show" {
                "\u{60}show\u{60}"
            } else {
                column
            };
            assignments.push(format!("{column} = ?"));
            binds.push(PlanBind::Number(i64::from(value)));
        }
    }
    if let Some(prices) = admin_plan_prices(&payload) {
        if !schema.has_column("v2_plan", "prices") {
            return xboard_failure(StatusCode::CONFLICT, "plan_prices_not_supported");
        }
        assignments.push("prices = ?".to_owned());
        binds.push(PlanBind::Text(prices));
    }
    if let Some(tags) = payload.tags.as_ref() {
        if !schema.has_column("v2_plan", "tags") {
            return xboard_failure(StatusCode::CONFLICT, "plan_tags_not_supported");
        }
        let tags = match serde_json::to_string(tags) {
            Ok(tags) => tags,
            Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "plan_tags_invalid"),
        };
        assignments.push("tags = ?".to_owned());
        binds.push(PlanBind::Text(tags));
    }
    if let Some(content) = payload.content.as_deref() {
        if !schema.has_column("v2_plan", "content") {
            return xboard_failure(StatusCode::CONFLICT, "plan_content_not_supported");
        }
        assignments.push("content = ?".to_owned());
        binds.push(PlanBind::Text(content.to_owned()));
    }
    let expected = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });

    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_plan_update");
        }
        if schema.has_column("v2_plan", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let mut sql = format!("UPDATE v2_plan SET {} WHERE id = ?", assignments.join(", "));
        if expected.is_some() && schema.has_column("v2_plan", "updated_at") {
            sql.push_str(" AND ");
            sql.push_str(UPDATED_AT_UNIX_SQL);
            sql.push_str(" = ?");
        }
        let mut query = sqlx::query(&sql);
        for bind in &binds {
            query = match bind {
                PlanBind::Number(value) => query.bind(*value),
                PlanBind::Text(value) => query.bind(value.clone()),
            };
        }
        query = query.bind(id);
        if let Some(expected) = expected.filter(|_| schema.has_column("v2_plan", "updated_at")) {
            query = query.bind(expected);
        }
        let result = match query.execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                record_audit(&state, &actor, "plan.update", "plan", Some(id), "failed").await;
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_update_failed");
            }
        };
        if result.rows_affected() == 0 {
            return xboard_failure(StatusCode::CONFLICT, "plan_not_found_or_conflict");
        }
        if payload.force_update.unwrap_or(false)
            && schema.has_table("v2_user")
            && schema.has_column("v2_user", "plan_id")
            && let Ok(Some(plan)) = load_plan_by_id(pool, schema, id).await
        {
            let mut user_assignments = Vec::<String>::new();
            let mut user_values = Vec::<i64>::new();
            if schema.has_column("v2_user", "group_id") {
                user_assignments.push("group_id = ?".to_owned());
                user_values.push(value_i64(plan.get("group_id")).unwrap_or_default());
            }
            if schema.has_column("v2_user", "transfer_enable") {
                user_assignments.push("transfer_enable = ?".to_owned());
                user_values.push(
                    value_i64(plan.get("transfer_enable"))
                        .unwrap_or_default()
                        .saturating_mul(1_073_741_824),
                );
            }
            if schema.has_column("v2_user", "speed_limit") {
                user_assignments.push("speed_limit = ?".to_owned());
                user_values.push(value_i64(plan.get("speed_limit")).unwrap_or_default());
            }
            if schema.has_column("v2_user", "device_limit") {
                user_assignments.push("device_limit = ?".to_owned());
                user_values.push(value_i64(plan.get("device_limit")).unwrap_or_default());
            }
            if schema.has_column("v2_user", "updated_at") {
                user_assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
            }
            if !user_assignments.is_empty() {
                let sql = format!(
                    "UPDATE v2_user SET {} WHERE plan_id = ?",
                    user_assignments.join(", ")
                );
                let mut update = sqlx::query(&sql);
                for value in user_values {
                    update = update.bind(value);
                }
                let _ = update.bind(id).execute(pool).await;
            }
        }
        record_audit(&state, &actor, "plan.update", "plan", Some(id), "success").await;
        return xboard_success(json!(true));
    }

    let Some(name) = payload
        .name
        .as_deref()
        .and_then(|value| validate_text(value, "name", 255).ok())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_name_required");
    };
    let Some(prices) = admin_plan_prices(&payload) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_prices_required");
    };
    for column in ["name", "group_id", "transfer_enable", "prices"] {
        if !schema.has_column("v2_plan", column) {
            return xboard_failure(StatusCode::CONFLICT, "plan_schema_incompatible");
        }
    }
    let mut columns = vec![
        "name".to_owned(),
        "group_id".to_owned(),
        "transfer_enable".to_owned(),
        "prices".to_owned(),
    ];
    let mut values = vec![
        "?".to_owned(),
        "?".to_owned(),
        "?".to_owned(),
        "?".to_owned(),
    ];
    let mut create_binds = vec![
        PlanBind::Text(name),
        PlanBind::Number(payload.group_id.unwrap_or_default()),
        PlanBind::Number(payload.transfer_enable.unwrap_or_default()),
        PlanBind::Text(prices),
    ];
    for (column, value) in [
        ("sell", payload.sell),
        ("show", payload.show),
        ("renew", payload.renew),
    ] {
        if schema.has_column("v2_plan", column) {
            columns.push(if column == "show" {
                "\u{60}show\u{60}".to_owned()
            } else {
                column.to_owned()
            });
            values.push("?".to_owned());
            create_binds.push(PlanBind::Number(i64::from(value.unwrap_or(true))));
        }
    }
    for (column, value) in [
        ("sort", payload.sort),
        ("speed_limit", payload.speed_limit),
        ("device_limit", payload.device_limit),
        ("capacity_limit", payload.capacity_limit),
        ("reset_traffic_method", payload.reset_traffic_method),
    ] {
        if let Some(value) = value.filter(|_| schema.has_column("v2_plan", column)) {
            columns.push(column.to_owned());
            values.push("?".to_owned());
            create_binds.push(PlanBind::Number(value));
        }
    }
    if let Some(content) = payload
        .content
        .as_ref()
        .filter(|_| schema.has_column("v2_plan", "content"))
    {
        columns.push("content".to_owned());
        values.push("?".to_owned());
        create_binds.push(PlanBind::Text(content.clone()));
    }
    if let Some(tags) = payload
        .tags
        .as_ref()
        .filter(|_| schema.has_column("v2_plan", "tags"))
    {
        let tags = match serde_json::to_string(tags) {
            Ok(tags) => tags,
            Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "plan_tags_invalid"),
        };
        columns.push("tags".to_owned());
        values.push("?".to_owned());
        create_binds.push(PlanBind::Text(tags));
    }
    if schema.has_column("v2_plan", "created_at") {
        columns.push("created_at".to_owned());
        values.push(epoch_or_now(schema, "v2_plan", "created_at").to_owned());
    }
    if schema.has_column("v2_plan", "updated_at") {
        columns.push("updated_at".to_owned());
        values.push(epoch_or_now(schema, "v2_plan", "updated_at").to_owned());
    }
    let sql = format!(
        "INSERT INTO v2_plan ({}) VALUES ({})",
        columns.join(", "),
        values.join(", ")
    );
    let mut query = sqlx::query(&sql);
    for bind in create_binds {
        query = match bind {
            PlanBind::Number(value) => query.bind(value),
            PlanBind::Text(value) => query.bind(value),
        };
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_create_failed"),
    };
    let id = result.last_insert_id() as i64;
    record_audit(&state, &actor, "plan.create", "plan", Some(id), "success").await;
    xboard_success(json!(true))
}

async fn admin_plan_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match load_plan_by_id(pool, &state.schema, id).await {
        Ok(Some(plan)) => xboard_success(plan),
        Ok(None) => xboard_failure(StatusCode::NOT_FOUND, "plan_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_query_failed"),
    }
}

async fn admin_plan_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminPlanDropRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    for (table, message) in [
        ("v2_order", "plan_has_orders"),
        ("v2_user", "plan_has_users"),
    ] {
        if state.schema.has_table(table) {
            let sql = format!("SELECT COUNT(*) AS count FROM {table} WHERE plan_id = ?");
            let count = sqlx::query(&sql)
                .bind(payload.id)
                .fetch_one(pool)
                .await
                .ok()
                .and_then(|row| row_i64(&row, "count"))
                .unwrap_or_default();
            if count > 0 {
                return xboard_failure(StatusCode::CONFLICT, message);
            }
        }
    }
    match sqlx::query("DELETE FROM v2_plan WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "plan.delete",
                "plan",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "plan_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_delete_failed"),
    }
}

async fn admin_plan_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminPlanSortRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if payload.ids.len() > 500
        || payload.ids.iter().any(|id| *id <= 0)
        || payload
            .ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != payload.ids.len()
        || !state.schema.has_column("v2_plan", "sort")
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "plan_sort_invalid");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_sort_begin_failed");
        }
    };
    for (index, id) in payload.ids.iter().enumerate() {
        let sql = if state.schema.has_column("v2_plan", "updated_at") {
            format!("UPDATE v2_plan SET sort = ?, {UPDATED_AT_ASSIGNMENT_SQL} WHERE id = ?")
        } else {
            "UPDATE v2_plan SET sort = ? WHERE id = ?".to_owned()
        };
        if sqlx::query(&sql)
            .bind((index + 1) as i64)
            .bind(id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_sort_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plan_sort_commit_failed");
    }
    record_audit(&state, &actor, "plan.sort", "plan", None, "success").await;
    xboard_success(json!(true))
}

async fn admin_plan_update_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(mut payload): Json<AdminPlanSaveRequest>,
) -> Response {
    payload.id = Some(id);
    admin_plan_save(State(state), headers, Json(payload)).await
}

async fn admin_plan_save_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPlanSaveRequest>,
) -> Response {
    admin_plan_save(State(state), headers, Json(payload)).await
}

async fn admin_plan_drop_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPlanDropRequest>,
) -> Response {
    admin_plan_drop(State(state), headers, Json(payload)).await
}

async fn admin_plan_sort_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPlanSortRequest>,
) -> Response {
    admin_plan_sort(State(state), headers, Json(payload)).await
}

async fn admin_order_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(status) = payload.commission_status else {
        return xboard_failure(StatusCode::BAD_REQUEST, "commission_status_required");
    };
    if ![0, 1, 2].contains(&status)
        || payload.trade_no.trim().is_empty()
        || !state.schema.has_column("v2_order", "commission_status")
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "commission_status_invalid");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let sql = if state.schema.has_column("v2_order", "updated_at") {
        format!(
            "UPDATE v2_order SET commission_status = ?, {UPDATED_AT_ASSIGNMENT_SQL} WHERE trade_no = ?"
        )
    } else {
        "UPDATE v2_order SET commission_status = ? WHERE trade_no = ?".to_owned()
    };
    match sqlx::query(&sql)
        .bind(status)
        .bind(payload.trade_no.trim())
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(&state, &actor, "order.update", "order", None, "success").await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "order_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_update_failed"),
    }
}

async fn admin_order_paid(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    for column in ["user_id", "plan_id", "period", "type", "status"] {
        if !state.schema.has_column("v2_order", column) {
            return xboard_failure(StatusCode::CONFLICT, "order_schema_incompatible");
        }
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_paid_begin_failed");
        }
    };
    let row =
        match sqlx::query("SELECT id, status FROM v2_order WHERE trade_no = ? LIMIT 1 FOR UPDATE")
            .bind(payload.trade_no.trim())
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "order_not_found"),
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed");
            }
        };
    if row_i64(&row, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_not_pending");
    }
    let order_id = row_i64(&row, "id").unwrap_or_default();
    let mut fields = vec!["status = 1".to_owned()];
    if state.schema.has_column("v2_order", "paid_at") {
        fields.push("paid_at = UNIX_TIMESTAMP()".to_owned());
    }
    if state.schema.has_column("v2_order", "callback_no") {
        fields.push("callback_no = 'manual_operation'".to_owned());
    }
    if state.schema.has_column("v2_order", "updated_at") {
        fields.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let updated = sqlx::query(&format!(
        "UPDATE v2_order SET {} WHERE id = ? AND status = 0",
        fields.join(", ")
    ))
    .bind(order_id)
    .execute(&mut *tx)
    .await;
    match updated {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return xboard_failure(StatusCode::CONFLICT, "order_not_pending"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_paid_failed"),
    }
    if let Err(message) = activate_order_tx(&mut tx, &state, order_id).await {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, message);
    }
    if tx.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "order_paid_commit_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "order.paid",
        "order",
        Some(order_id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_order_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_order", "user_id")
        || !state.schema.has_column("v2_order", "status")
    {
        return xboard_failure(StatusCode::CONFLICT, "order_schema_incompatible");
    }
    let balance_expr = if state.schema.has_column("v2_order", "balance_amount") {
        "COALESCE(balance_amount, 0)"
    } else {
        "0"
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "order_cancel_begin_failed",
            );
        }
    };
    let row = match sqlx::query(&format!(
        "SELECT id, user_id, {balance_expr} AS balance_amount, status FROM v2_order WHERE trade_no = ? LIMIT 1 FOR UPDATE"
    ))
    .bind(payload.trade_no.trim())
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "order_not_found"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    };
    if row_i64(&row, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_not_pending");
    }
    let order_id = row_i64(&row, "id").unwrap_or_default();
    let user_id = row_i64(&row, "user_id").unwrap_or_default();
    let refund = row_i64(&row, "balance_amount").unwrap_or_default().max(0);
    let mut fields = vec!["status = 2".to_owned()];
    if state.schema.has_column("v2_order", "updated_at") {
        fields.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let cancelled = sqlx::query(&format!(
        "UPDATE v2_order SET {} WHERE id = ? AND status = 0",
        fields.join(", ")
    ))
    .bind(order_id)
    .execute(&mut *tx)
    .await;
    match cancelled {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return xboard_failure(StatusCode::CONFLICT, "order_not_pending"),
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_cancel_failed"),
    }
    if refund > 0 && state.schema.has_column("v2_user", "balance") {
        let sql = if state.schema.has_column("v2_user", "updated_at") {
            format!(
                "UPDATE v2_user SET balance = balance + ?, {} WHERE id = ?",
                UPDATED_AT_ASSIGNMENT_SQL
            )
        } else {
            "UPDATE v2_user SET balance = balance + ? WHERE id = ?".to_owned()
        };
        if sqlx::query(&sql)
            .bind(refund)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_refund_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "order_cancel_commit_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "order.cancel",
        "order",
        Some(order_id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_order_update_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    admin_order_update(State(state), headers, Json(payload)).await
}

async fn admin_order_paid_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    admin_order_paid(State(state), headers, Json(payload)).await
}

async fn admin_order_cancel_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminOrderActionRequest>,
) -> Response {
    admin_order_cancel(State(state), headers, Json(payload)).await
}

async fn admin_traffic_summary(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let node_stat_table = if state.schema.has_table("v2_server_stat") {
        "v2_server_stat"
    } else {
        "v2_stat_server"
    };
    let node_stat_rows = match count_table(pool, &state.schema, node_stat_table).await {
        Ok(value) => value,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "traffic_summary_failed"),
    };
    let load_history_rows = match count_table(pool, &state.schema, "v2_server_machine_load_history")
        .await
    {
        Ok(value) => value,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "traffic_summary_failed"),
    };
    let runtime = state.runtime.read().await;
    let runtime_members = runtime.runtime_member_count(now_unix());
    let runtime_traffic = runtime.traffic_totals_all();
    Json(json!({
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state),
        "node_stat_rows": node_stat_rows,
        "load_history_rows": load_history_rows,
        "traffic_write_owner": "7node",
        "runtime_reports_connected": runtime_members > 0,
        "runtime_members": runtime_members,
        "runtime_traffic": runtime_traffic,
        "traffic_receipts_persistent": state.traffic_receipts_persistent,
        "traffic_receipt_store": if state.traffic_receipts_persistent { "mysql" } else { "bounded_memory" },
        "reason": if runtime_members > 0 { "7Node runtime reports are present in the bounded read model" } else { "7Node protocol/runtime reporting is a separate integration gate" }
    }))
    .into_response()
}

fn runtime_report_key() -> Option<String> {
    env::var("SEVENBOARD_RUNTIME_REPORT_KEY")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn require_runtime_report(headers: &HeaderMap) -> Result<(), Box<Response>> {
    let Some(expected) = runtime_report_key() else {
        return Err(Box::new(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime_reports_disabled",
        )));
    };
    let actual = headers
        .get("x-7node-report-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();
    if actual != expected {
        return Err(Box::new(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid_runtime_report_key",
        )));
    }
    Ok(())
}

#[derive(Debug)]
enum TrafficPersistenceError {
    Client(String),
    Storage,
}

fn traffic_client_error(error: impl Into<String>) -> TrafficPersistenceError {
    TrafficPersistenceError::Client(error.into())
}

fn persisted_receipt_from_row(
    row: &sqlx::mysql::MySqlRow,
    duplicate: bool,
) -> Result<fabric::TrafficReceipt, TrafficPersistenceError> {
    let batch_id = row_string(row, "batch_id")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let logical_id = row_i64(row, "logical_id")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let member_id = row_i64(row, "member_id")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let accepted_records = row_u64(row, "record_count")
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let upload_bytes = row_u64(row, "upload_bytes")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let download_bytes = row_u64(row, "download_bytes")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    let accepted_at_unix = row_u64(row, "accepted_at_unix")
        .ok_or_else(|| traffic_client_error("persisted_traffic_receipt_invalid"))?;
    Ok(fabric::TrafficReceipt {
        batch_id,
        logical_id,
        member_id,
        accepted_records,
        upload_bytes,
        download_bytes,
        duplicate,
        accepted_at_unix,
    })
}

async fn persisted_batch_by_id(
    executor: impl sqlx::Executor<'_, Database = sqlx::MySql>,
    batch_id: &str,
) -> Result<Option<sqlx::mysql::MySqlRow>, sqlx::Error> {
    sqlx::query(
        "SELECT batch_id, logical_id, member_id, node_epoch, first_sequence, record_count, \
         upload_bytes, download_bytes, accepted_at_unix, payload_sha256 \
         FROM sevenboard_traffic_batches WHERE batch_id = ? LIMIT 1",
    )
    .bind(batch_id)
    .fetch_optional(executor)
    .await
}

fn traffic_batch_digest(payload: &fabric::TrafficBatch) -> String {
    let bytes = serde_json::to_vec(payload).expect("traffic batch is serializable");
    format!("{:x}", Sha256::digest(bytes))
}

async fn logical_node_group_ids(
    executor: impl sqlx::Executor<'_, Database = sqlx::MySql>,
    schema: &SchemaSnapshot,
    logical_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    if !schema.has_column("v2_server", "group_ids") {
        return Ok(Vec::new());
    }
    let projection = node_select_sql(schema);
    let row = sqlx::query(&format!(
        "SELECT node_group_ids FROM ({projection}) AS node_projection \
         WHERE logical_id = ? AND enabled <> 0 ORDER BY id ASC LIMIT 1"
    ))
    .bind(logical_id)
    .fetch_optional(executor)
    .await?;
    Ok(row
        .and_then(|row| row_string(&row, "node_group_ids"))
        .map(|raw| flash_group_ids(&Value::String(raw)))
        .unwrap_or_default())
}

async fn persist_runtime_traffic_batch(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    runtime: &mut fabric::RuntimeRegistry,
    payload: fabric::TrafficBatch,
    accepted_at_unix: u64,
) -> Result<fabric::TrafficReceipt, TrafficPersistenceError> {
    fabric::RuntimeRegistry::validate_traffic_report(&payload, accepted_at_unix)
        .map_err(traffic_client_error)?;
    if !runtime.member_matches(payload.logical_id, payload.member_id) {
        return Err(traffic_client_error("runtime_member_not_registered"));
    }
    let payload_sha256 = traffic_batch_digest(&payload);
    let mut transaction = pool
        .begin()
        .await
        .map_err(|_| TrafficPersistenceError::Storage)?;

    if let Some(row) = persisted_batch_by_id(&mut *transaction, &payload.batch_id)
        .await
        .map_err(|_| TrafficPersistenceError::Storage)?
    {
        let stored_logical_id = row_i64(&row, "logical_id").unwrap_or_default();
        let stored_member_id = row_i64(&row, "member_id").unwrap_or_default();
        let stored_epoch = row_u64(&row, "node_epoch").unwrap_or_default();
        let stored_digest = row_string(&row, "payload_sha256").ok_or_else(|| {
            traffic_client_error("persisted_traffic_receipt_missing_payload_digest")
        })?;
        if stored_logical_id != payload.logical_id
            || stored_member_id != payload.member_id
            || stored_epoch != payload.node_epoch
        {
            let _ = transaction.rollback().await;
            return Err(traffic_client_error("traffic_batch_identity_conflict"));
        }
        if stored_digest != payload_sha256 {
            let _ = transaction.rollback().await;
            return Err(traffic_client_error("traffic_batch_payload_conflict"));
        }
        let receipt = persisted_receipt_from_row(&row, true)?;
        let _ = transaction.rollback().await;
        return Ok(receipt);
    }

    let plan = runtime
        .plan_traffic(&payload, accepted_at_unix)
        .map_err(traffic_client_error)?;
    if plan.receipt.duplicate {
        let _ = transaction.rollback().await;
        return Ok(plan.receipt);
    }

    let groups = logical_node_group_ids(&mut *transaction, schema, payload.logical_id)
        .await
        .map_err(|_| TrafficPersistenceError::Storage)?;
    if groups.is_empty() {
        let _ = transaction.rollback().await;
        return Err(traffic_client_error("traffic_node_groups_empty"));
    }

    let sequence_row = sqlx::query(
        "SELECT MAX(last_sequence) AS last_sequence \
         FROM sevenboard_traffic_batches WHERE member_id = ? AND node_epoch = ?",
    )
    .bind(payload.member_id)
    .bind(payload.node_epoch)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|_| TrafficPersistenceError::Storage)?;
    if row_u64(&sequence_row, "last_sequence")
        .is_some_and(|last_sequence| payload.first_sequence <= last_sequence)
    {
        let _ = transaction.rollback().await;
        return Err(traffic_client_error("traffic_sequence_replay_or_overlap"));
    }

    let result = sqlx::query(
        "INSERT INTO sevenboard_traffic_batches \
         (batch_id, logical_id, member_id, node_epoch, first_sequence, last_sequence, \
           record_count, upload_bytes, download_bytes, accepted_at_unix, payload_sha256) \
          VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON DUPLICATE KEY UPDATE batch_id = batch_id",
    )
    .bind(&payload.batch_id)
    .bind(payload.logical_id)
    .bind(payload.member_id)
    .bind(payload.node_epoch)
    .bind(payload.first_sequence)
    .bind(plan.sequence_end)
    .bind(payload.records.len() as u64)
    .bind(plan.upload_bytes)
    .bind(plan.download_bytes)
    .bind(accepted_at_unix)
    .bind(&payload_sha256)
    .execute(&mut *transaction)
    .await
    .map_err(|_| TrafficPersistenceError::Storage)?;

    if result.rows_affected() == 0 {
        if let Some(row) = persisted_batch_by_id(&mut *transaction, &payload.batch_id)
            .await
            .map_err(|_| TrafficPersistenceError::Storage)?
        {
            let stored_logical_id = row_i64(&row, "logical_id").unwrap_or_default();
            let stored_member_id = row_i64(&row, "member_id").unwrap_or_default();
            let stored_epoch = row_u64(&row, "node_epoch").unwrap_or_default();
            if stored_logical_id != payload.logical_id
                || stored_member_id != payload.member_id
                || stored_epoch != payload.node_epoch
            {
                let _ = transaction.rollback().await;
                return Err(traffic_client_error("traffic_batch_identity_conflict"));
            }
            if row_string(&row, "payload_sha256").as_deref() != Some(payload_sha256.as_str()) {
                let _ = transaction.rollback().await;
                return Err(traffic_client_error("traffic_batch_payload_conflict"));
            }
            let receipt = persisted_receipt_from_row(&row, true)?;
            let _ = transaction.rollback().await;
            return Ok(receipt);
        }
        let _ = transaction.rollback().await;
        return Err(traffic_client_error("traffic_sequence_replay_or_overlap"));
    }

    let group_placeholders = std::iter::repeat_n("?", groups.len())
        .collect::<Vec<_>>()
        .join(",");
    let update_sql = format!(
        "UPDATE v2_user SET u = COALESCE(u, 0) + ?, d = COALESCE(d, 0) + ? \
         WHERE id = ? AND group_id IN ({group_placeholders})"
    );
    for record in &payload.records {
        let upload = i64::try_from(record.upload_bytes)
            .map_err(|_| traffic_client_error("traffic_upload_overflow"))?;
        let download = i64::try_from(record.download_bytes)
            .map_err(|_| traffic_client_error("traffic_download_overflow"))?;
        let mut update = sqlx::query(&update_sql)
            .bind(upload)
            .bind(download)
            .bind(record.user_id);
        for group in &groups {
            update = update.bind(*group);
        }
        let changed = update
            .execute(&mut *transaction)
            .await
            .map_err(|_| TrafficPersistenceError::Storage)?
            .rows_affected();
        if changed != 1 {
            let _ = transaction.rollback().await;
            return Err(traffic_client_error("traffic_user_not_in_node_group"));
        }
    }

    transaction
        .commit()
        .await
        .map_err(|_| TrafficPersistenceError::Storage)?;
    let receipt = plan.receipt.clone();
    runtime.apply_traffic_plan(payload, plan);
    Ok(receipt)
}

async fn runtime_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<fabric::MemberHeartbeat>,
) -> Response {
    if let Err(response) = require_runtime_report(&headers) {
        return *response;
    }
    let accepted_at_unix = now_unix();
    let mut runtime = state.runtime.write().await;
    match runtime.record_heartbeat(payload, accepted_at_unix) {
        Ok(ack) => {
            let _ = state.events.send(
                json!({
                    "type": "runtime_change",
                    "logical_id": ack.logical_id,
                    "member_id": ack.member_id,
                    "accepted_at_unix": ack.accepted_at_unix
                })
                .to_string(),
            );
            Json(json!({"accepted": true, "ack": ack})).into_response()
        }
        Err(error) => api_error_owned(StatusCode::BAD_REQUEST, error),
    }
}

async fn runtime_traffic_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<fabric::TrafficBatch>,
) -> Response {
    if let Err(response) = require_runtime_report(&headers) {
        return *response;
    }
    let accepted_at_unix = now_unix();
    let mut runtime = state.runtime.write().await;
    if state.write_enabled && !state.traffic_receipts_persistent {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "traffic_receipt_persistence_unavailable",
        );
    }
    if state.write_enabled {
        let Some(pool) = state.db.as_ref() else {
            return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
        };
        match persist_runtime_traffic_batch(
            pool,
            &state.schema,
            &mut runtime,
            payload,
            accepted_at_unix,
        )
        .await
        {
            Ok(receipt) => Json(json!({
                "accepted": true,
                "receipt": receipt,
                "durable": true,
                "receipt_store": "mysql"
            }))
            .into_response(),
            Err(TrafficPersistenceError::Client(error)) => {
                api_error_owned(StatusCode::BAD_REQUEST, error)
            }
            Err(TrafficPersistenceError::Storage) => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "traffic_receipt_persistence_failed",
            ),
        }
    } else {
        match runtime.record_traffic(payload, accepted_at_unix) {
            Ok(receipt) => Json(json!({
                "accepted": true,
                "receipt": receipt,
                "durable": false,
                "receipt_store": "bounded_memory"
            }))
            .into_response(),
            Err(error) => api_error_owned(StatusCode::BAD_REQUEST, error),
        }
    }
}

#[derive(Clone, Debug)]
struct FlashIdentity {
    machine_id: Option<i64>,
}

fn flash_intervals() -> (u64, u64) {
    let push = env::var("SEVENBOARD_FLASH_PUSH_INTERVAL")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(10, 3_600);
    let pull = env::var("SEVENBOARD_FLASH_PULL_INTERVAL")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(30, 3_600);
    (push, pull)
}

fn flash_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_server")
        && schema.has_table("v2_user")
        && schema.has_column("v2_server", "id")
        && schema.has_column("v2_server", "type")
        && schema.has_column("v2_server", "machine_id")
        && schema.has_column("v2_server", "server_port")
        && schema.has_column("v2_user", "id")
        && schema.has_column("v2_user", "uuid")
        && schema.has_column("v2_user", "banned")
}

fn flash_auth_token(auth: &flash::Auth) -> Option<&str> {
    auth.token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// XBoard has two legacy client shapes in the field: the Go client embeds
/// auth fields in the JSON body, while the current Rust 7Node sends the
/// payload at the JSON root and puts auth in the query string. Accept both
/// shapes without weakening token validation.
fn merge_flash_auth(body: flash::Auth, query: flash::Auth) -> flash::Auth {
    flash::Auth {
        token: body.token.or(query.token),
        machine_id: body.machine_id.or(query.machine_id),
        node_id: body.node_id.or(query.node_id),
        node_type: body.node_type.or(query.node_type),
    }
}

async fn authenticate_flash(
    state: &AppState,
    auth: &flash::Auth,
) -> Result<FlashIdentity, Response> {
    let Some(pool) = state.db.as_ref() else {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "database_not_ready",
        ));
    };
    if !flash_schema_ready(&state.schema) {
        return Err(api_error(StatusCode::CONFLICT, "flash_schema_incompatible"));
    }
    let Some(token) = flash_auth_token(auth) else {
        return Err(api_error(StatusCode::UNAUTHORIZED, "flash_auth_required"));
    };

    if let Some(machine_id) = auth.machine_id.filter(|id| *id > 0) {
        if !state.schema.has_table("v2_server_machine")
            || !state.schema.has_column("v2_server_machine", "id")
            || !state.schema.has_column("v2_server_machine", "token")
        {
            return Err(api_error(
                StatusCode::CONFLICT,
                "flash_machine_schema_incompatible",
            ));
        }
        let active_predicate = if state.schema.has_column("v2_server_machine", "is_active") {
            " AND is_active <> 0"
        } else {
            ""
        };
        let sql = format!(
            "SELECT id FROM v2_server_machine WHERE id = ? AND token = ?{active_predicate} LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(machine_id)
            .bind(token)
            .fetch_optional(pool)
            .await
            .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "flash_auth_query_failed"))?;
        if row.is_none() {
            return Err(api_error(StatusCode::UNAUTHORIZED, "flash_auth_invalid"));
        }
        return Ok(FlashIdentity {
            machine_id: Some(machine_id),
        });
    }

    let Some(expected) = env::var("SEVENBOARD_LEGACY_NODE_TOKEN")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "legacy_node_auth_disabled",
        ));
    };
    if token != expected {
        return Err(api_error(StatusCode::UNAUTHORIZED, "flash_auth_invalid"));
    }
    if auth.node_id.filter(|id| *id > 0).is_none()
        && auth
            .node_type
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "legacy_node_identity_required",
        ));
    }
    Ok(FlashIdentity { machine_id: None })
}

fn flash_column(schema: &SchemaSnapshot, column: &str, alias: &str) -> String {
    if schema.has_column("v2_server", column) {
        format!("CAST(`{column}` AS CHAR) AS `{alias}`")
    } else {
        format!("NULL AS `{alias}`")
    }
}

fn user_column(schema: &SchemaSnapshot, column: &str, alias: &str) -> String {
    if schema.has_column("v2_user", column) {
        format!("CAST(`{column}` AS CHAR) AS `{alias}`")
    } else {
        format!("NULL AS `{alias}`")
    }
}

fn user_projection_sql(schema: &SchemaSnapshot) -> String {
    format!(
        "SELECT id, {email}, {password}, {password_algo}, {password_salt}, {uuid}, {token}, \
         {invite_user_id}, {discount}, {commission_rate}, {group_id}, {plan_id}, {balance}, {commission_balance}, {commission_type}, {t}, \
         {u}, {d}, {transfer_enable}, {banned}, {is_admin}, {is_staff}, {speed_limit}, \
         {device_limit}, {expired_at}, {next_reset_at}, {last_reset_at}, {online_count}, \
         {last_online_at}, {created_at}, {updated_at} FROM v2_user",
        email = user_column(schema, "email", "user_email"),
        password = user_column(schema, "password", "user_password"),
        password_algo = user_column(schema, "password_algo", "user_password_algo"),
        password_salt = user_column(schema, "password_salt", "user_password_salt"),
        uuid = user_column(schema, "uuid", "user_uuid"),
        token = user_column(schema, "token", "user_token"),
        invite_user_id = user_column(schema, "invite_user_id", "user_invite_user_id"),
        discount = user_column(schema, "discount", "user_discount"),
        commission_rate = user_column(schema, "commission_rate", "user_commission_rate"),
        group_id = user_column(schema, "group_id", "user_group_id"),
        plan_id = user_column(schema, "plan_id", "user_plan_id"),
        balance = user_column(schema, "balance", "user_balance"),
        commission_balance = user_column(schema, "commission_balance", "user_commission_balance"),
        commission_type = user_column(schema, "commission_type", "user_commission_type"),
        t = user_column(schema, "t", "user_t"),
        u = user_column(schema, "u", "user_u"),
        d = user_column(schema, "d", "user_d"),
        transfer_enable = user_column(schema, "transfer_enable", "user_transfer_enable"),
        banned = user_column(schema, "banned", "user_banned"),
        is_admin = user_column(schema, "is_admin", "user_is_admin"),
        is_staff = user_column(schema, "is_staff", "user_is_staff"),
        speed_limit = user_column(schema, "speed_limit", "user_speed_limit"),
        device_limit = user_column(schema, "device_limit", "user_device_limit"),
        expired_at = user_column(schema, "expired_at", "user_expired_at"),
        next_reset_at = user_column(schema, "next_reset_at", "user_next_reset_at"),
        last_reset_at = user_column(schema, "last_reset_at", "user_last_reset_at"),
        online_count = user_column(schema, "online_count", "user_online_count"),
        last_online_at = user_column(schema, "last_online_at", "user_last_online_at"),
        created_at = user_column(schema, "created_at", "user_created_at"),
        updated_at = user_column(schema, "updated_at", "user_updated_at"),
    )
}

async fn read_user_row(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    id: i64,
) -> Result<Option<MySqlRow>, sqlx::Error> {
    let sql = format!("{} WHERE id = ? LIMIT 1", user_projection_sql(schema));
    sqlx::query(&sql).bind(id).fetch_optional(pool).await
}

fn json_number_or_string(row: &MySqlRow, column: &str) -> Value {
    row_i64(row, column).map_or_else(
        || row_string(row, column).map_or(Value::Null, |value| json!(value)),
        |number| json!(number),
    )
}

fn user_json(row: &MySqlRow, include_secret_url: bool) -> Value {
    let mut value = json!({
        "id": row_i64(row, "id").unwrap_or_default(),
        "email": row_string(row, "user_email"),
        "uuid": row_string(row, "user_uuid"),
        "invite_user_id": json_number_or_string(row, "user_invite_user_id"),
        "discount": json_number_or_string(row, "user_discount"),
        "commission_rate": json_number_or_string(row, "user_commission_rate"),
        "plan_id": json_number_or_string(row, "user_plan_id"),
        "group_id": json_number_or_string(row, "user_group_id"),
        "balance": json_number_or_string(row, "user_balance"),
        "commission_balance": json_number_or_string(row, "user_commission_balance"),
        "commission_type": json_number_or_string(row, "user_commission_type"),
        "t": json_number_or_string(row, "user_t"),
        "u": json_number_or_string(row, "user_u"),
        "d": json_number_or_string(row, "user_d"),
        "transfer_enable": json_number_or_string(row, "user_transfer_enable"),
        "banned": json_number_or_string(row, "user_banned").as_i64().unwrap_or_default() != 0,
        "is_admin": json_number_or_string(row, "user_is_admin").as_i64().unwrap_or_default() != 0,
        "is_staff": json_number_or_string(row, "user_is_staff").as_i64().unwrap_or_default() != 0,
        "speed_limit": json_number_or_string(row, "user_speed_limit"),
        "device_limit": json_number_or_string(row, "user_device_limit"),
        "expired_at": json_number_or_string(row, "user_expired_at"),
        "next_reset_at": json_number_or_string(row, "user_next_reset_at"),
        "last_reset_at": json_number_or_string(row, "user_last_reset_at"),
        "online_count": json_number_or_string(row, "user_online_count"),
        "last_online_at": row_string(row, "user_last_online_at"),
        "created_at": json_number_or_string(row, "user_created_at"),
        "updated_at": json_number_or_string(row, "user_updated_at"),
    });
    if include_secret_url
        && let Some(token) = row_string(row, "user_token").filter(|token| !token.is_empty())
    {
        value["subscribe_url"] = json!(subscription_url(&token));
    }
    value
}

fn public_base_url() -> Option<String> {
    env::var("SEVENBOARD_PUBLIC_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
}

fn subscription_url(token: &str) -> String {
    let path = format!("/api/v1/client/subscribe?token={}", url_component(token));
    public_base_url().map_or(path.clone(), |base| format!("{base}{path}"))
}

fn plan_projection_sql(schema: &SchemaSnapshot) -> String {
    let price_columns = [
        "month_price",
        "quarter_price",
        "half_year_price",
        "year_price",
        "two_year_price",
        "three_year_price",
        "onetime_price",
        "reset_price",
    ];
    let legacy_prices = price_columns
        .iter()
        .map(|column| user_column_for_table(schema, "v2_plan", column, column))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT id, {name}, {group_id}, {transfer_enable}, {prices}, {legacy_prices}, \
         {sell}, {show}, {sort}, {renew}, {speed_limit}, {device_limit}, {content}, {tags}, \
         {capacity_limit}, {reset_traffic_method}, {created_at}, {updated_at} FROM v2_plan",
        name = user_column_for_table(schema, "v2_plan", "name", "plan_name"),
        group_id = user_column_for_table(schema, "v2_plan", "group_id", "plan_group_id"),
        transfer_enable =
            user_column_for_table(schema, "v2_plan", "transfer_enable", "plan_transfer_enable"),
        prices = user_column_for_table(schema, "v2_plan", "prices", "plan_prices"),
        legacy_prices = legacy_prices,
        sell = user_column_for_table(schema, "v2_plan", "sell", "plan_sell"),
        show = user_column_for_table(schema, "v2_plan", "show", "plan_show"),
        sort = user_column_for_table(schema, "v2_plan", "sort", "plan_sort"),
        renew = user_column_for_table(schema, "v2_plan", "renew", "plan_renew"),
        speed_limit = user_column_for_table(schema, "v2_plan", "speed_limit", "plan_speed_limit"),
        device_limit =
            user_column_for_table(schema, "v2_plan", "device_limit", "plan_device_limit"),
        content = user_column_for_table(schema, "v2_plan", "content", "plan_content"),
        tags = user_column_for_table(schema, "v2_plan", "tags", "plan_tags"),
        capacity_limit =
            user_column_for_table(schema, "v2_plan", "capacity_limit", "plan_capacity_limit"),
        reset_traffic_method = user_column_for_table(
            schema,
            "v2_plan",
            "reset_traffic_method",
            "plan_reset_traffic_method"
        ),
        created_at = user_column_for_table(schema, "v2_plan", "created_at", "plan_created_at"),
        updated_at = user_column_for_table(schema, "v2_plan", "updated_at", "plan_updated_at"),
    )
}

fn user_column_for_table(
    schema: &SchemaSnapshot,
    table: &str,
    column: &str,
    alias: &str,
) -> String {
    if schema.has_column(table, column) {
        format!("CAST(`{column}` AS CHAR) AS `{alias}`")
    } else {
        format!("NULL AS `{alias}`")
    }
}

fn parse_json_column(row: &MySqlRow, column: &str) -> Value {
    row_string(row, column)
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or(Value::Null)
}

fn price_cents(value: &Value) -> Value {
    let amount = match value {
        Value::Number(value) => value.as_f64(),
        Value::String(value) => value.parse::<f64>().ok(),
        _ => None,
    };
    amount
        .map(|value| json!((value * 100.0).round() as i64))
        .unwrap_or(Value::Null)
}

fn plan_price(prices: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .find_map(|key| prices.get(*key).filter(|value| !value.is_null()))
        .map(price_cents)
        .unwrap_or(Value::Null)
}

fn plan_json(row: &MySqlRow) -> Value {
    let mut prices = parse_json_column(row, "plan_prices");
    if prices.is_null() {
        let mut legacy = serde_json::Map::new();
        for (key, column) in [
            ("month", "month_price"),
            ("quarter", "quarter_price"),
            ("half_year", "half_year_price"),
            ("year", "year_price"),
            ("two_year", "two_year_price"),
            ("three_year", "three_year_price"),
            ("onetime", "onetime_price"),
            ("reset", "reset_price"),
        ] {
            let value = json_number_or_string(row, column);
            if !value.is_null() {
                legacy.insert(key.to_owned(), value);
            }
        }
        prices = Value::Object(legacy);
    }
    let month_price = plan_price(&prices, &["monthly", "month"]);
    let quarter_price = plan_price(&prices, &["quarterly", "quarter"]);
    let half_year_price = plan_price(&prices, &["half_yearly", "half_year"]);
    let year_price = plan_price(&prices, &["yearly", "year"]);
    let two_year_price = plan_price(&prices, &["two_yearly", "two_year"]);
    let three_year_price = plan_price(&prices, &["three_yearly", "three_year"]);
    let onetime_price = plan_price(&prices, &["onetime"]);
    let reset_price = plan_price(&prices, &["reset_traffic", "reset"]);
    json!({
        "id": row_i64(row, "id").unwrap_or_default(),
        "name": row_string(row, "plan_name").unwrap_or_default(),
        "group_id": json_number_or_string(row, "plan_group_id"),
        "transfer_enable": json_number_or_string(row, "plan_transfer_enable"),
        "prices": prices,
        "month_price": month_price,
        "quarter_price": quarter_price,
        "half_year_price": half_year_price,
        "year_price": year_price,
        "two_year_price": two_year_price,
        "three_year_price": three_year_price,
        "onetime_price": onetime_price,
        "reset_price": reset_price,
        "sell": json_number_or_string(row, "plan_sell").as_i64().unwrap_or_default() != 0,
        "show": json_number_or_string(row, "plan_show").as_i64().unwrap_or_default() != 0,
        "sort": json_number_or_string(row, "plan_sort"),
        "renew": json_number_or_string(row, "plan_renew").as_i64().unwrap_or(1) != 0,
        "speed_limit": json_number_or_string(row, "plan_speed_limit"),
        "device_limit": json_number_or_string(row, "plan_device_limit"),
        "content": row_string(row, "plan_content"),
        "tags": parse_json_column(row, "plan_tags"),
        "reset_traffic_method": json_number_or_string(row, "plan_reset_traffic_method"),
        "capacity_limit": json_number_or_string(row, "plan_capacity_limit"),
        "created_at": json_number_or_string(row, "plan_created_at"),
        "updated_at": json_number_or_string(row, "plan_updated_at"),
    })
}

async fn fetch_plans(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    user_only: bool,
) -> Result<Vec<Value>, sqlx::Error> {
    if !schema.has_table("v2_plan") || !schema.has_column("v2_plan", "id") {
        return Ok(Vec::new());
    }
    let mut sql = plan_projection_sql(schema);
    sql.push_str(" WHERE 1 = 1");
    if schema.has_column("v2_plan", "show") {
        sql.push_str(" AND `show` <> 0");
    }
    if user_only && schema.has_column("v2_plan", "sell") {
        sql.push_str(" AND `sell` <> 0");
    }
    if schema.has_column("v2_plan", "sort") {
        sql.push_str(" ORDER BY sort IS NULL, sort ASC, id ASC");
    } else {
        sql.push_str(" ORDER BY id ASC");
    }
    let rows = sqlx::query(&sql).fetch_all(pool).await?;
    Ok(rows.iter().map(plan_json).collect())
}

fn flash_node_sql(schema: &SchemaSnapshot) -> String {
    let logical = if let Some(column) = logical_id_column(schema) {
        format!("CAST(COALESCE(NULLIF(CAST(`{column}` AS SIGNED), 0), id) AS SIGNED) AS logical_id")
    } else {
        "id AS logical_id".to_owned()
    };
    let enabled = if schema.has_column("v2_server", "enabled") {
        "CAST(enabled AS SIGNED) AS enabled".to_owned()
    } else {
        "1 AS enabled".to_owned()
    };
    format!(
        "SELECT id, {logical}, {enabled}, {type}, {name}, {host}, {server_port}, \
         {machine_id}, {group_ids}, {protocol_settings}, {custom_outbounds}, {custom_routes}, {cert_config} \
         FROM v2_server",
        type = flash_column(schema, "type", "node_type"),
        name = flash_column(schema, "name", "node_name"),
        host = flash_column(schema, "host", "node_host"),
        server_port = flash_column(schema, "server_port", "node_server_port"),
        machine_id = flash_column(schema, "machine_id", "node_machine_id"),
        group_ids = flash_column(schema, "group_ids", "node_group_ids"),
        protocol_settings = flash_column(schema, "protocol_settings", "node_protocol_settings"),
        custom_outbounds = flash_column(schema, "custom_outbounds", "node_custom_outbounds"),
        custom_routes = flash_column(schema, "custom_routes", "node_custom_routes"),
        cert_config = flash_column(schema, "cert_config", "node_cert_config"),
    )
}

fn row_string(row: &sqlx::mysql::MySqlRow, column: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(column)
        .ok()
        .flatten()
        .or_else(|| {
            row.try_get::<Option<Vec<u8>>, _>(column)
                .ok()
                .flatten()
                .and_then(|value| String::from_utf8(value).ok())
        })
}

fn row_i64(row: &sqlx::mysql::MySqlRow, column: &str) -> Option<i64> {
    row.try_get::<i64, _>(column)
        .ok()
        .or_else(|| {
            row.try_get::<u64, _>(column)
                .ok()
                .and_then(|value| i64::try_from(value).ok())
        })
        .or_else(|| row_string(row, column).and_then(|value| value.parse::<i64>().ok()))
}

fn row_u64(row: &sqlx::mysql::MySqlRow, column: &str) -> Option<u64> {
    row.try_get::<Option<u64>, _>(column)
        .ok()
        .flatten()
        .or_else(|| {
            row.try_get::<Option<i64>, _>(column)
                .ok()
                .flatten()
                .and_then(|value| u64::try_from(value).ok())
        })
        .or_else(|| {
            row.try_get::<Option<String>, _>(column)
                .ok()
                .flatten()
                .and_then(|value| value.parse::<u64>().ok())
        })
        .or_else(|| {
            row.try_get::<Option<Vec<u8>>, _>(column)
                .ok()
                .flatten()
                .and_then(|value| String::from_utf8(value).ok())
                .and_then(|value| value.parse::<u64>().ok())
        })
}

fn node_fields_from_row(row: &sqlx::mysql::MySqlRow) -> flash::NodeFields {
    let id = row_i64(row, "id").unwrap_or_default();
    flash::NodeFields {
        id,
        machine_id: row_i64(row, "node_machine_id"),
        node_type: row_string(row, "node_type").unwrap_or_else(|| "unknown".to_owned()),
        server_port: row_i64(row, "node_server_port").unwrap_or_default(),
        protocol_settings: flash::parse_json(
            row_string(row, "node_protocol_settings").as_deref(),
            Value::Object(Default::default()),
        ),
        custom_outbounds: flash::parse_json(
            row_string(row, "node_custom_outbounds").as_deref(),
            Value::Array(Vec::new()),
        ),
        custom_routes: flash::parse_json(
            row_string(row, "node_custom_routes").as_deref(),
            Value::Array(Vec::new()),
        ),
        cert_config: flash::parse_json(row_string(row, "node_cert_config").as_deref(), Value::Null),
        group_ids: flash::parse_json(
            row_string(row, "node_group_ids").as_deref(),
            Value::Array(Vec::new()),
        ),
        logical_id: row_i64(row, "logical_id").unwrap_or(id),
        enabled: row_i64(row, "enabled").unwrap_or(1) != 0,
    }
}

const MAX_NODE_CONFIG_PATCH_BYTES: usize = 512 * 1024;

fn normalized_config_key(key: &str) -> String {
    key.chars()
        .filter(|character| *character != '_' && *character != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn sensitive_config_key(key: &str) -> bool {
    matches!(
        normalized_config_key(key).as_str(),
        "password"
            | "passwd"
            | "secret"
            | "token"
            | "apikey"
            | "privatekey"
            | "serverkey"
            | "keycontent"
            | "certcontent"
            | "dnsenv"
    ) || {
        let key = normalized_config_key(key);
        key.ends_with("password")
            || key.ends_with("privatekey")
            || key.ends_with("secret")
            || key.ends_with("token")
    }
}

fn config_reference_key(key: &str) -> bool {
    matches!(
        normalized_config_key(key).as_str(),
        "dnsenvrefs" | "certcontentenv" | "keycontentenv"
    )
}

fn redact_config_value(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    if config_reference_key(key) {
                        (key.clone(), value.clone())
                    } else if sensitive_config_key(key) {
                        (key.clone(), json!("[REDACTED]"))
                    } else {
                        (key.clone(), redact_config_value(value))
                    }
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_config_value).collect()),
        _ => value.clone(),
    }
}

fn validate_config_patch(value: &Value, field: &str) -> Result<(), String> {
    let encoded = serde_json::to_vec(value).map_err(|_| format!("{field}_invalid_json"))?;
    if encoded.len() > MAX_NODE_CONFIG_PATCH_BYTES {
        return Err(format!("{field}_too_large"));
    }
    fn walk(value: &Value, field: &str) -> Result<(), String> {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if key.chars().any(char::is_control) {
                        return Err(format!("{field}_control_key"));
                    }
                    if config_reference_key(key) {
                        let valid_reference = if normalized_config_key(key) == "dnsenvrefs" {
                            value.as_object().is_some_and(|references| {
                                references.values().all(|reference| {
                                    reference.as_str().is_some_and(|name| {
                                        !name.is_empty()
                                            && name.chars().all(|character| {
                                                character.is_ascii_alphanumeric()
                                                    || matches!(character, '_' | '-')
                                            })
                                    })
                                })
                            })
                        } else {
                            value.as_str().is_some_and(|reference| {
                                !reference.is_empty()
                                    && reference.chars().all(|character| {
                                        character.is_ascii_alphanumeric()
                                            || matches!(character, '_' | '-')
                                    })
                            })
                        };
                        if !valid_reference {
                            return Err(format!("{field}_invalid_secret_reference"));
                        }
                        continue;
                    }
                    if sensitive_config_key(key) {
                        return Err(format!("{field}_secret_value_must_use_reference"));
                    }
                    walk(value, field)?;
                }
            }
            Value::Array(values) => {
                for value in values {
                    walk(value, field)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(value, field)
}

fn merge_config_patch(current: Value, patch: Value, field: &str) -> Result<Value, String> {
    validate_config_patch(&patch, field)?;
    if patch.is_null() {
        return Ok(Value::Null);
    }
    let patch = patch
        .as_object()
        .ok_or_else(|| format!("{field}_must_be_object_or_null"))?;
    let mut merged = current.as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        merged.insert(key.clone(), value.clone());
    }
    let merged = Value::Object(merged);
    validate_config_patch(&merged, field)?;
    Ok(merged)
}

fn validate_node_type(value: &str) -> Result<String, String> {
    let value = validate_text(value, "type", 64)?;
    if value.trim().is_empty() {
        return Err("type_empty".into());
    }
    Ok(value)
}

fn validate_json_array(value: Value, field: &str) -> Result<String, String> {
    if !value.is_array() {
        return Err(format!("{field}_must_be_array"));
    }
    validate_config_patch(&value, field)?;
    serde_json::to_string(&value).map_err(|_| format!("{field}_invalid_json"))
}

fn validate_group_ids(value: Value) -> Result<String, String> {
    let values = value
        .as_array()
        .ok_or_else(|| "group_ids_must_be_array".to_owned())?;
    if values.len() > 1_024 {
        return Err("group_ids_too_many".to_owned());
    }
    let mut groups = Vec::with_capacity(values.len());
    for value in values {
        let group = match value {
            Value::Number(number) => number.as_i64().or_else(|| {
                number
                    .as_u64()
                    .and_then(|number| i64::try_from(number).ok())
            }),
            Value::String(text) => text.trim().parse::<i64>().ok(),
            _ => None,
        }
        .ok_or_else(|| "group_ids_must_contain_positive_integers".to_owned())?;
        if group <= 0 {
            return Err("group_ids_must_contain_positive_integers".to_owned());
        }
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    serde_json::to_string(&groups).map_err(|_| "group_ids_invalid_json".to_owned())
}

fn node_config_view(fields: &flash::NodeFields) -> NodeConfigView {
    let effective = flash::node_config(fields, 60, 30);
    NodeConfigView {
        node_type: fields.node_type.clone(),
        protocol_settings: redact_config_value(&fields.protocol_settings),
        cert_config: redact_config_value(&fields.cert_config),
        custom_outbounds: redact_config_value(&fields.custom_outbounds),
        custom_routes: redact_config_value(&fields.custom_routes),
        group_ids: redact_config_value(&fields.group_ids),
        effective_node_config: redact_config_value(&effective),
        secret_values_redacted: true,
    }
}

async fn read_node_config(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    id: i64,
) -> Result<Option<NodeConfigView>, sqlx::Error> {
    let sql = format!("{} WHERE id = ? LIMIT 1", flash_node_sql(schema));
    let row = sqlx::query(&sql).bind(id).fetch_optional(pool).await?;
    Ok(row.map(|row| node_config_view(&node_fields_from_row(&row))))
}

async fn flash_node_for_request(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    identity: &FlashIdentity,
    auth: &flash::Auth,
) -> Result<Option<flash::NodeFields>, sqlx::Error> {
    let node_id = auth.node_id.filter(|id| *id > 0);
    let node_type = auth
        .node_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if node_id.is_none() && node_type.is_none() {
        // Older machine clients authenticate only with machine_id and omit a
        // node_id on their initial config/user/report calls.  The machine
        // token is already bound to the physical machine, so resolve the
        // first enabled node deterministically for that legacy shape.  Newer
        // clients send node_id and take the stricter branch below.
        if let Some(machine_id) = identity.machine_id {
            let enabled = if schema.has_column("v2_server", "enabled") {
                " AND enabled <> 0"
            } else {
                ""
            };
            let order = if schema.has_column("v2_server", "sort") {
                " ORDER BY sort IS NULL, sort ASC, id ASC"
            } else {
                " ORDER BY id ASC"
            };
            let sql = format!(
                "{} WHERE machine_id = ?{enabled}{order} LIMIT 1",
                flash_node_sql(schema)
            );
            let row = sqlx::query(&sql)
                .bind(machine_id)
                .fetch_optional(pool)
                .await?;
            return Ok(row.map(|row| node_fields_from_row(&row)));
        }
        return Ok(None);
    }
    let mut conditions = Vec::new();
    if node_id.is_some() {
        conditions.push("id = ?".to_owned());
    } else {
        conditions.push("type = ?".to_owned());
        if schema.has_column("v2_server", "enabled") {
            conditions.push("enabled <> 0".to_owned());
        }
    }
    if let Some(machine_id) = identity.machine_id {
        conditions.push("machine_id = ?".to_owned());
        let sql = format!(
            "{} WHERE {} ORDER BY id ASC LIMIT 1",
            flash_node_sql(schema),
            conditions.join(" AND ")
        );
        let mut query = sqlx::query(&sql);
        if let Some(node_id) = node_id {
            query = query.bind(node_id);
        } else if let Some(node_type) = node_type {
            query = query.bind(node_type);
        }
        query = query.bind(machine_id);
        let row = query.fetch_optional(pool).await?;
        return Ok(row.map(|row| node_fields_from_row(&row)));
    }
    let sql = format!(
        "{} WHERE {} ORDER BY id ASC LIMIT 1",
        flash_node_sql(schema),
        conditions.join(" AND ")
    );
    let mut query = sqlx::query(&sql);
    if let Some(node_id) = node_id {
        query = query.bind(node_id);
    } else if let Some(node_type) = node_type {
        query = query.bind(node_type);
    }
    let row = query.fetch_optional(pool).await?;
    Ok(row.map(|row| node_fields_from_row(&row)))
}

async fn authenticated_flash_node(
    state: &AppState,
    auth: &flash::Auth,
) -> Result<flash::NodeFields, Response> {
    let identity = authenticate_flash(state, auth).await?;
    let Some(pool) = state.db.as_ref() else {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "database_not_ready",
        ));
    };
    match flash_node_for_request(pool, &state.schema, &identity, auth).await {
        Ok(Some(node)) if node.enabled => Ok(node),
        Ok(Some(_)) => Err(api_error(StatusCode::NOT_FOUND, "flash_node_disabled")),
        Ok(None) => Err(api_error(StatusCode::NOT_FOUND, "flash_node_not_found")),
        Err(_) => Err(api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "flash_node_query_failed",
        )),
    }
}

async fn flash_nodes_for_machine(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    machine_id: i64,
) -> Result<Vec<(i64, String, String)>, sqlx::Error> {
    let enabled = if schema.has_column("v2_server", "enabled") {
        " AND enabled <> 0"
    } else {
        ""
    };
    let order = if schema.has_column("v2_server", "sort") {
        " ORDER BY sort IS NULL, sort ASC, id ASC"
    } else {
        " ORDER BY id ASC"
    };
    let rows = sqlx::query(&format!(
        "SELECT id, {type}, {name} FROM v2_server \
         WHERE machine_id = ?{enabled}{order}",
        type = flash_column(schema, "type", "node_type"),
        name = flash_column(schema, "name", "node_name"),
    ))
    .bind(machine_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row_i64(row, "id").unwrap_or_default(),
                row_string(row, "node_type").unwrap_or_else(|| "unknown".to_owned()),
                row_string(row, "node_name").unwrap_or_default(),
            )
        })
        .collect())
}

async fn flash_handshake(State(state): State<AppState>, Json(auth): Json<flash::Auth>) -> Response {
    if let Err(response) = authenticate_flash(&state, &auth).await {
        return response;
    }
    let (push_interval, pull_interval) = flash_intervals();
    Json(json!({
        "websocket": {"enabled": false},
        "settings": {"push_interval": push_interval, "pull_interval": pull_interval},
        "metering": {
            "enabled": state.traffic_receipts_persistent,
            "endpoint": "/api/v1/node/traffic/batches",
            "max_records": fabric::MAX_TRAFFIC_RECORDS_PER_BATCH,
            "ack": "durable"
        }
    }))
    .into_response()
}

async fn flash_machine_nodes(
    State(state): State<AppState>,
    Json(auth): Json<flash::Auth>,
) -> Response {
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(machine_id) = identity.machine_id else {
        return api_error(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let nodes = match flash_nodes_for_machine(pool, &state.schema, machine_id).await {
        Ok(nodes) => nodes,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed"),
    };
    let (push_interval, pull_interval) = flash_intervals();
    let nodes = nodes
        .into_iter()
        .map(|(id, node_type, name)| json!({"id": id, "type": node_type, "name": name}))
        .collect::<Vec<_>>();
    Json(json!({
        "nodes": nodes,
        "base_config": {"push_interval": push_interval, "pull_interval": pull_interval}
    }))
    .into_response()
}

fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim() == etag)
}

fn response_with_etag(value: Value, etag: String) -> Response {
    let mut headers = HeaderMap::new();
    if let Ok(value) = etag.parse() {
        headers.insert(header::ETAG, value);
    }
    (StatusCode::OK, headers, Json(value)).into_response()
}

async fn flash_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(auth): Query<flash::Auth>,
) -> Response {
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let node = match flash_node_for_request(pool, &state.schema, &identity, &auth).await {
        Ok(Some(node)) if node.enabled => node,
        Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "flash_config_query_failed",
            );
        }
    };
    let (push_interval, pull_interval) = flash_intervals();
    let value = flash::node_config(&node, push_interval, pull_interval);
    let serialized = match serde_json::to_vec(&value) {
        Ok(serialized) => serialized,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "flash_config_encode_failed",
            );
        }
    };
    let etag = format!("\"{}\"", hex_digest(&serialized));
    if if_none_match(&headers, &etag) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    response_with_etag(value, etag)
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}

fn flash_group_ids(value: &Value) -> Vec<i64> {
    let value = match value {
        Value::String(raw) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        other => other.clone(),
    };
    let Some(values) = value.as_array() else {
        return Vec::new();
    };
    let mut groups = Vec::new();
    for value in values {
        let group = match value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse::<i64>().ok(),
            _ => None,
        };
        if let Some(group) = group.filter(|group| *group > 0)
            && !groups.contains(&group)
        {
            groups.push(group);
        }
    }
    groups
}

async fn flash_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(auth): Query<flash::Auth>,
) -> Response {
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let user_schema_ready = state.schema.has_column("v2_user", "group_id")
        && state.schema.has_column("v2_user", "speed_limit")
        && state.schema.has_column("v2_user", "device_limit")
        && state.schema.has_column("v2_user", "expired_at")
        && state.schema.has_column("v2_user", "transfer_enable")
        && state.schema.has_column("v2_user", "u")
        && state.schema.has_column("v2_user", "d");
    if !user_schema_ready {
        return api_error(StatusCode::CONFLICT, "flash_user_schema_incompatible");
    }
    // Resolve the node for every authentication shape. XBoard's user
    // projection is group-scoped; returning the complete active-user table
    // would leak users to unrelated nodes and build oversized snapshots.
    let node = match flash_node_for_request(pool, &state.schema, &identity, &auth).await {
        Ok(Some(node)) if node.enabled => node,
        Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed"),
    };
    let groups = flash_group_ids(&node.group_ids);
    let group_predicate = if groups.is_empty() {
        "1 = 0".to_owned()
    } else {
        format!(
            "group_id IN ({})",
            std::iter::repeat_n("?", groups.len())
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let user_updated = if state.schema.has_column("v2_user", "updated_at") {
        "CAST(updated_at AS CHAR) AS user_updated_at"
    } else {
        "NULL AS user_updated_at"
    };
    let expiry_predicate = if state.schema.is_epoch_timestamp("v2_user", "expired_at") {
        "(expired_at IS NULL OR expired_at = 0 OR expired_at >= UNIX_TIMESTAMP())"
    } else {
        "(expired_at IS NULL OR expired_at >= CURRENT_TIMESTAMP())"
    };
    let user_query = format!(
        "SELECT id, uuid, COALESCE(speed_limit, 0) AS speed_limit, \
         COALESCE(device_limit, 0) AS device_limit, {user_updated} \
         FROM v2_user WHERE banned = 0 \
         AND {group_predicate} \
         AND {expiry_predicate} \
         AND (transfer_enable IS NULL OR transfer_enable = 0 OR u + d < transfer_enable) \
         ORDER BY id ASC",
    );
    let mut statement = sqlx::query(&user_query);
    for group in groups {
        statement = statement.bind(group);
    }
    let rows = match statement.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_user_query_failed"),
    };
    let users = rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id").unwrap_or_default(),
                "uuid": row_string(row, "uuid").unwrap_or_default(),
                "speed_limit": row.try_get::<i64, _>("speed_limit").unwrap_or_default(),
                "device_limit": row.try_get::<i64, _>("device_limit").unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    let value = json!({"users": users});
    let serialized = match serde_json::to_vec(&value) {
        Ok(serialized) => serialized,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "flash_user_encode_failed",
            );
        }
    };
    let etag = format!("\"{}\"", hex_digest(&serialized));
    if if_none_match(&headers, &etag) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    response_with_etag(value, etag)
}

fn flash_cpu_millis(status: Option<&flash::FlashStatus>) -> u16 {
    status
        .and_then(|status| status.cpu)
        .unwrap_or_default()
        .clamp(0.0, 1.0)
        .mul_add(1_000.0, 0.0) as u16
}

fn flash_status_json(status: Option<&flash::FlashStatus>) -> Value {
    let Some(status) = status else {
        return Value::Object(Default::default());
    };
    json!({
        "cpu": status.cpu.unwrap_or_default(),
        "mem": {"total": status.mem.total.unwrap_or_default(), "used": status.mem.used.unwrap_or_default()},
        "swap": {"total": status.swap.total.unwrap_or_default(), "used": status.swap.used.unwrap_or_default()},
        "disk": {"total": status.disk.total.unwrap_or_default(), "used": status.disk.used.unwrap_or_default()},
        "net": status.net.as_ref().map(|net| json!({
            "in_speed": net.in_speed.unwrap_or_default(),
            "out_speed": net.out_speed.unwrap_or_default()
        }))
    })
}

async fn persist_flash_machine_status(
    state: &AppState,
    machine_id: i64,
    status: Option<&flash::FlashStatus>,
) -> Result<(), &'static str> {
    if !state.write_enabled {
        return Ok(());
    }
    let Some(pool) = state.db.as_ref() else {
        return Err("database_not_ready");
    };
    let status_json = serde_json::to_string(&flash_status_json(status))
        .map_err(|_| "flash_status_encode_failed")?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| "flash_status_begin_failed")?;
    let mut fields = vec!["last_seen_at = ?", "load_status = ?"];
    if state.schema.has_column("v2_server_machine", "updated_at") {
        fields.push("updated_at = CURRENT_TIMESTAMP");
    }
    let sql = format!(
        "UPDATE v2_server_machine SET {} WHERE id = ?",
        fields.join(", ")
    );
    let result = sqlx::query(&sql)
        .bind(now_unix() as i64)
        .bind(status_json)
        .bind(machine_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| "flash_status_update_failed")?;
    if result.rows_affected() == 0 {
        return Err("flash_machine_not_found");
    }
    if state.schema.has_table("v2_server_machine_load_history") {
        let status = status.cloned().unwrap_or_default();
        let history_sql = "INSERT INTO v2_server_machine_load_history \
            (machine_id, cpu, mem_total, mem_used, disk_total, disk_used, net_in_speed, net_out_speed, recorded_at, created_at, updated_at) \
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)";
        sqlx::query(history_sql)
            .bind(machine_id)
            .bind(status.cpu.unwrap_or_default())
            .bind(status.mem.total.unwrap_or_default())
            .bind(status.mem.used.unwrap_or_default())
            .bind(status.disk.total.unwrap_or_default())
            .bind(status.disk.used.unwrap_or_default())
            .bind(status.net.as_ref().and_then(|net| net.in_speed))
            .bind(status.net.as_ref().and_then(|net| net.out_speed))
            .bind(now_unix() as i64)
            .execute(&mut *tx)
            .await
            .map_err(|_| "flash_status_history_failed")?;
    }
    tx.commit()
        .await
        .map_err(|_| "flash_status_commit_failed")?;
    Ok(())
}

async fn persist_flash_traffic(
    state: &AppState,
    node: &flash::NodeFields,
    records: &[fabric::TrafficRecord],
) -> Result<usize, &'static str> {
    if !state.write_enabled || records.is_empty() {
        return Ok(0);
    }
    let Some(pool) = state.db.as_ref() else {
        return Err("database_not_ready");
    };
    let groups = flash_group_ids(&node.group_ids);
    let group_filter = if state.schema.has_column("v2_user", "group_id") {
        if groups.is_empty() {
            // XBoard's user projection is empty when a node has no groups;
            // keep the legacy report path from charging an arbitrary user by
            // id when the node could not have received that user.
            return Ok(0);
        }
        Some(
            std::iter::repeat_n("?", groups.len())
                .collect::<Vec<_>>()
                .join(","),
        )
    } else {
        None
    };
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| "flash_traffic_begin_failed")?;
    let mut changed = 0;
    for record in records {
        let upload = i64::try_from(record.upload_bytes).map_err(|_| "flash_upload_overflow")?;
        let download =
            i64::try_from(record.download_bytes).map_err(|_| "flash_download_overflow")?;
        if upload < 0 || download < 0 {
            return Err("flash_counter_must_be_non_negative");
        }
        let sql = if let Some(group_filter) = &group_filter {
            format!(
                "UPDATE v2_user SET u = u + ?, d = d + ? WHERE id = ? AND banned = 0 AND group_id IN ({group_filter})"
            )
        } else {
            "UPDATE v2_user SET u = u + ?, d = d + ? WHERE id = ? AND banned = 0".to_owned()
        };
        let mut query = sqlx::query(&sql)
            .bind(upload)
            .bind(download)
            .bind(record.user_id);
        for group in &groups {
            query = query.bind(group);
        }
        let result = query
            .execute(&mut *tx)
            .await
            .map_err(|_| "flash_traffic_update_failed")?;
        changed += result.rows_affected() as usize;
    }
    tx.commit()
        .await
        .map_err(|_| "flash_traffic_commit_failed")?;
    Ok(changed)
}

async fn flash_machine_status(
    State(state): State<AppState>,
    Query(query_auth): Query<flash::Auth>,
    Json(payload): Json<flash::MachineStatusPayload>,
) -> Response {
    let auth = merge_flash_auth(payload.auth.clone(), query_auth);
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    // Legacy UniProxy status reports do not carry `machine_id`. Resolve the
    // physical machine through the authenticated node when the schema has it;
    // if it does not, still acknowledge the report without claiming a durable
    // machine write so old nodes do not enter a reconnect loop.
    let machine_id = if let Some(machine_id) = identity.machine_id {
        Some(machine_id)
    } else {
        let Some(pool) = state.db.as_ref() else {
            return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
        };
        match flash_node_for_request(pool, &state.schema, &identity, &auth).await {
            Ok(Some(node)) if node.enabled => node.machine_id,
            Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
            Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
            Err(_) => {
                return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed");
            }
        }
    };
    let status = payload.status();
    let status = Some(&status);
    let durable_write = state.write_enabled && machine_id.is_some();
    if let Some(machine_id) = machine_id {
        if let Err(error) = persist_flash_machine_status(&state, machine_id, status).await {
            return api_error_owned(StatusCode::INTERNAL_SERVER_ERROR, error);
        }
        state.flash_machines.write().await.insert(
            machine_id,
            FlashMachineSnapshot {
                machine_id,
                received_at_unix: now_unix(),
                cpu_millis: flash_cpu_millis(status),
                memory_total_bytes: status.and_then(|status| status.mem.total),
                memory_used_bytes: status.and_then(|status| status.mem.used),
                net_in_speed: status
                    .and_then(|status| status.net.as_ref().and_then(|net| net.in_speed)),
                net_out_speed: status
                    .and_then(|status| status.net.as_ref().and_then(|net| net.out_speed)),
                durable_write,
            },
        );
    }
    // UniProxy::status returns the normal XBoard success envelope.  The
    // machine id and durability state remain visible through `/meta` and the
    // admin fabric view rather than changing the node-facing wire body.
    let _ = (machine_id, durable_write);
    Json(json!({"data": true, "code": 0, "message": "success"})).into_response()
}

async fn flash_report(
    State(state): State<AppState>,
    Json(payload): Json<flash::Report>,
) -> Response {
    let identity = match authenticate_flash(&state, &payload.auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let node = match flash_node_for_request(pool, &state.schema, &identity, &payload.auth).await {
        Ok(Some(node)) if node.enabled => node,
        Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed"),
    };
    let report_machine_id = identity.machine_id.or(node.machine_id);
    let records = match flash::traffic_records(&payload) {
        Ok(records) => records,
        Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
    };
    let accepted_at_unix = now_unix();
    let heartbeat = match flash::heartbeat(
        &payload,
        node.logical_id,
        node.id,
        report_machine_id,
        node.enabled,
        accepted_at_unix,
    ) {
        Ok(heartbeat) => heartbeat,
        Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
    };
    let reported_online_user_count = heartbeat.online_user_count;
    let mut runtime = state.runtime.write().await;
    let heartbeat_ack = match runtime.record_heartbeat(heartbeat, accepted_at_unix) {
        Ok(ack) => ack,
        Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
    };
    drop(runtime);

    let durable_traffic_records = match persist_flash_traffic(&state, &node, &records).await {
        Ok(count) => count,
        Err(error) => return api_error_owned(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let durable_status = if let Some(machine_id) = report_machine_id {
        match persist_flash_machine_status(&state, machine_id, payload.status.as_ref()).await {
            Ok(()) => state.write_enabled,
            Err(error) => return api_error_owned(StatusCode::INTERNAL_SERVER_ERROR, error),
        }
    } else {
        false
    };
    if let Some(machine_id) = report_machine_id {
        let status = payload.status.as_ref();
        state.flash_machines.write().await.insert(
            machine_id,
            FlashMachineSnapshot {
                machine_id,
                received_at_unix: accepted_at_unix,
                cpu_millis: flash_cpu_millis(status),
                memory_total_bytes: status.and_then(|status| status.mem.total),
                memory_used_bytes: status.and_then(|status| status.mem.used),
                net_in_speed: status
                    .and_then(|status| status.net.as_ref().and_then(|net| net.in_speed)),
                net_out_speed: status
                    .and_then(|status| status.net.as_ref().and_then(|net| net.out_speed)),
                durable_write: durable_status,
            },
        );
    }
    let _ = state.events.send(
        json!({
            "type": "flash_runtime_change",
            "logical_id": heartbeat_ack.logical_id,
            "member_id": heartbeat_ack.member_id,
            "accepted_at_unix": heartbeat_ack.accepted_at_unix,
            "traffic_records": records.len()
        })
        .to_string(),
    );
    // XBoard's ServerController::report contract is the small
    // `{"data":true}` acknowledgement.  Diagnostics remain available from
    // the admin/runtime endpoints; keeping this body exact also lets the Rust
    // outbox distinguish a committed report from an HTML/error payload.
    let _ = (
        durable_traffic_records,
        durable_status,
        reported_online_user_count,
        heartbeat_ack,
    );
    Json(json!({"data": true})).into_response()
}

async fn flash_legacy_push(
    State(state): State<AppState>,
    Query(query_auth): Query<flash::Auth>,
    Json(payload): Json<flash::LegacyTraffic>,
) -> Response {
    let auth = merge_flash_auth(payload.auth.clone(), query_auth);
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let node = match flash_node_for_request(pool, &state.schema, &identity, &auth).await {
        Ok(Some(node)) if node.enabled => node,
        Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed"),
    };
    let records = match flash::traffic_records_from_map(&payload.traffic) {
        Ok(records) => records,
        Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
    };
    if let Err(error) = persist_flash_traffic(&state, &node, &records).await {
        return api_error_owned(StatusCode::INTERNAL_SERVER_ERROR, error);
    }
    let _ = state.events.send(
        json!({
            "type": "flash_legacy_traffic",
            "node_id": node.id,
            "traffic_records": records.len()
        })
        .to_string(),
    );
    // This is the exact UniProxy success envelope used by XBoard's legacy
    // controller.  The Rust/Go clients only treat the HTTP ACK as durable;
    // admin/runtime views expose the richer aggregates separately.
    Json(json!({"data": true})).into_response()
}

async fn flash_legacy_alive(
    State(state): State<AppState>,
    Query(query_auth): Query<flash::Auth>,
    Json(payload): Json<flash::LegacyAlive>,
) -> Response {
    let auth = merge_flash_auth(payload.auth.clone(), query_auth);
    let identity = match authenticate_flash(&state, &auth).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let node = match flash_node_for_request(pool, &state.schema, &identity, &auth).await {
        Ok(Some(node)) if node.enabled => node,
        Ok(Some(_)) => return api_error(StatusCode::NOT_FOUND, "flash_node_disabled"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "flash_node_not_found"),
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "flash_node_query_failed"),
    };
    let accepted_at_unix = now_unix();
    let report = flash::Report {
        auth,
        traffic: BTreeMap::new(),
        alive: payload.alive,
        online: BTreeMap::new(),
        status: None,
        metrics: None,
    };
    let heartbeat = match flash::heartbeat(
        &report,
        node.logical_id,
        node.id,
        identity.machine_id.or(node.machine_id),
        node.enabled,
        accepted_at_unix,
    ) {
        Ok(heartbeat) => heartbeat,
        Err(error) => return api_error_owned(StatusCode::BAD_REQUEST, error),
    };
    let online_user_count = heartbeat.online_user_count;
    let mut runtime = state.runtime.write().await;
    if let Err(error) = runtime.record_heartbeat(heartbeat, accepted_at_unix) {
        return api_error_owned(StatusCode::BAD_REQUEST, error);
    }
    drop(runtime);
    let _ = state.events.send(
        json!({
            "type": "flash_legacy_alive",
            "node_id": node.id,
            "online_user_count": online_user_count
        })
        .to_string(),
    );
    Json(json!({"data": true})).into_response()
}

async fn flash_alivelist(
    State(state): State<AppState>,
    Query(auth): Query<flash::Auth>,
) -> Response {
    let node = match authenticated_flash_node(&state, &auth).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    let counts = state
        .runtime
        .read()
        .await
        .member_online_user_counts(node.logical_id, node.id, now_unix())
        .unwrap_or_default();
    let alive = counts
        .into_iter()
        .map(|(user_id, count)| (user_id.to_string(), i64::from(count)))
        .collect::<BTreeMap<_, _>>();
    // XBoard returns this endpoint outside its normal status envelope.
    Json(json!({"alive": alive})).into_response()
}

async fn tidalab_user_rows(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    node: &flash::NodeFields,
) -> Result<Vec<MySqlRow>, &'static str> {
    if !schema.has_table("v2_user")
        || !schema.has_column("v2_user", "id")
        || !schema.has_column("v2_user", "uuid")
        || !schema.has_column("v2_user", "group_id")
        || !schema.has_column("v2_user", "banned")
        || !schema.has_column("v2_user", "expired_at")
        || !schema.has_column("v2_user", "transfer_enable")
        || !schema.has_column("v2_user", "speed_limit")
        || !schema.has_column("v2_user", "device_limit")
        || !schema.has_column("v2_user", "u")
        || !schema.has_column("v2_user", "d")
    {
        return Err("flash_user_schema_incompatible");
    }
    let groups = flash_group_ids(&node.group_ids);
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let group_predicate = format!(
        "group_id IN ({})",
        std::iter::repeat_n("?", groups.len())
            .collect::<Vec<_>>()
            .join(",")
    );
    // MySQL installations in the XBoard ecosystem use both integer epochs
    // and DATETIME/TIMESTAMP for `expired_at`; comparing against one guessed
    // type can silently admit expired accounts. Inspect the value shape for
    // every row so both forms remain compatible, including zero timestamps.
    let expiry_predicate = "(expired_at IS NULL OR \
        (CAST(expired_at AS CHAR) REGEXP '^[0-9]{9,}$' AND CAST(expired_at AS UNSIGNED) >= UNIX_TIMESTAMP()) OR \
        (CAST(expired_at AS CHAR) NOT REGEXP '^[0-9]{9,}$' AND expired_at >= CURRENT_TIMESTAMP()))";
    let sql = format!(
        "SELECT id, uuid, COALESCE(speed_limit, 0) AS speed_limit, \
         COALESCE(device_limit, 0) AS device_limit \
         FROM v2_user WHERE banned = 0 AND {group_predicate} \
         AND {expiry_predicate} \
         AND u + d < transfer_enable \
         ORDER BY id ASC"
    );
    let mut query = sqlx::query(&sql);
    for group in groups {
        query = query.bind(group);
    }
    query
        .fetch_all(pool)
        .await
        .map_err(|_| "flash_user_query_failed")
}

async fn tidalab_shadowsocks_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(auth): Query<flash::Auth>,
) -> Response {
    let node = match authenticated_flash_node(&state, &auth).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if !node.node_type.to_ascii_lowercase().contains("shadowsocks") {
        return xboard_failure(StatusCode::BAD_REQUEST, "flash_node_type_mismatch");
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let rows = match tidalab_user_rows(pool, &state.schema, &node).await {
        Ok(rows) => rows,
        Err(error) => return api_error(StatusCode::CONFLICT, error),
    };
    let cipher = node
        .protocol_settings
        .get("cipher")
        .and_then(Value::as_str)
        .unwrap_or("chacha20-ietf-poly1305");
    let data = rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id"),
                "port": node.server_port,
                "cipher": cipher,
                "secret": row_string(row, "uuid").unwrap_or_default()
            })
        })
        .collect::<Vec<_>>();
    let body = json!({"data": data});
    let etag = format!("\"{}\"", hex_digest(body.to_string().as_bytes()));
    if if_none_match(&headers, &etag) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    response_with_etag(body, etag)
}

async fn tidalab_trojan_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(auth): Query<flash::Auth>,
) -> Response {
    let node = match authenticated_flash_node(&state, &auth).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if !node.node_type.eq_ignore_ascii_case("trojan") {
        return xboard_failure(StatusCode::BAD_REQUEST, "flash_node_type_mismatch");
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let rows = match tidalab_user_rows(pool, &state.schema, &node).await {
        Ok(rows) => rows,
        Err(error) => return api_error(StatusCode::CONFLICT, error),
    };
    let data = rows
        .iter()
        .map(|row| {
            json!({
                "id": row_i64(row, "id"),
                "speed_limit": json_number_or_string(row, "speed_limit"),
                "device_limit": json_number_or_string(row, "device_limit"),
                "trojan_user": {"password": row_string(row, "uuid").unwrap_or_default()}
            })
        })
        .collect::<Vec<_>>();
    let body = json!({"msg": "ok", "data": data});
    let etag = format!("\"{}\"", hex_digest(body.to_string().as_bytes()));
    if if_none_match(&headers, &etag) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    response_with_etag(body, etag)
}

async fn tidalab_trojan_config(
    State(state): State<AppState>,
    Query(query): Query<TidalabConfigQuery>,
) -> Response {
    let auth = query.auth();
    let node = match authenticated_flash_node(&state, &auth).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if !node.node_type.eq_ignore_ascii_case("trojan") {
        return xboard_failure(StatusCode::BAD_REQUEST, "flash_node_type_mismatch");
    }
    let server_name = node
        .protocol_settings
        .get("server_name")
        .and_then(Value::as_str)
        .or_else(|| {
            node.protocol_settings
                .get("serverName")
                .and_then(Value::as_str)
        })
        .unwrap_or("domain.com");
    let api_port = query.local_port().unwrap_or(10_000).clamp(1, 65_535);
    Json(json!({
        "run_type": "server",
        "local_addr": "0.0.0.0",
        "local_port": node.server_port,
        "remote_addr": "www.taobao.com",
        "remote_port": 80,
        "password": [],
        "ssl": {
            "cert": "/root/.cert/server.crt",
            "key": "/root/.cert/server.key",
            "sni": server_name
        },
        "api": {
            "enabled": true,
            "api_addr": "127.0.0.1",
            "api_port": api_port
        }
    }))
    .into_response()
}

fn tidalab_records(payload: &Value) -> Result<Vec<fabric::TrafficRecord>, &'static str> {
    let values = payload
        .as_array()
        .or_else(|| payload.get("data").and_then(Value::as_array))
        .ok_or("tidalab_payload_must_be_array")?;
    // The PHP implementation first keyed this payload by user ID, so a
    // duplicate entry used the last reported counters. Preserve that wire
    // behavior while preventing duplicate durable increments in Rust.
    let mut by_user = BTreeMap::new();
    for item in values {
        let object = item.as_object().ok_or("tidalab_record_invalid")?;
        let user_id = value_i64(object.get("user_id")).ok_or("tidalab_user_id_invalid")?;
        let upload_bytes = value_i64(object.get("u")).ok_or("tidalab_upload_invalid")?;
        let download_bytes = value_i64(object.get("d")).ok_or("tidalab_download_invalid")?;
        if user_id <= 0 || upload_bytes < 0 || download_bytes < 0 {
            return Err("tidalab_record_invalid");
        }
        by_user.insert(
            user_id,
            fabric::TrafficRecord {
                user_id,
                upload_bytes: upload_bytes as u64,
                download_bytes: download_bytes as u64,
            },
        );
    }
    Ok(by_user.into_values().collect())
}

async fn tidalab_submit(
    state: AppState,
    auth: flash::Auth,
    payload: Value,
    expected_type: &str,
) -> Response {
    let node = match authenticated_flash_node(&state, &auth).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if node.node_type.to_ascii_lowercase() != expected_type {
        return xboard_failure(StatusCode::BAD_REQUEST, "flash_node_type_mismatch");
    }
    let records = match tidalab_records(&payload) {
        Ok(records) => records,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    if let Err(error) = persist_flash_traffic(&state, &node, &records).await {
        return api_error_owned(StatusCode::INTERNAL_SERVER_ERROR, error);
    }
    Json(json!({"ret": 1, "msg": "ok"})).into_response()
}

async fn tidalab_shadowsocks_submit(
    State(state): State<AppState>,
    Query(auth): Query<flash::Auth>,
    Json(payload): Json<Value>,
) -> Response {
    tidalab_submit(state, auth, payload, "shadowsocks").await
}

async fn tidalab_trojan_submit(
    State(state): State<AppState>,
    Query(auth): Query<flash::Auth>,
    Json(payload): Json<Value>,
) -> Response {
    tidalab_submit(state, auth, payload, "trojan").await
}

async fn admin_fabric_logical_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FabricQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let limit = query.limit.unwrap_or(100).clamp(1, 200) as i64;
    let cursor = query.cursor.unwrap_or(0);
    let projection = node_select_sql(&state.schema);
    let sql = format!(
        "SELECT logical_id, COUNT(*) AS member_count, \
         CAST(SUM(CASE WHEN enabled <> 0 THEN 1 ELSE 0 END) AS SIGNED) AS enabled_members, \
         COALESCE(MIN(name), '') AS display_name \
         FROM ({projection}) AS node_projection \
         WHERE logical_id > ? GROUP BY logical_id ORDER BY logical_id ASC LIMIT ?"
    );
    let rows = match sqlx::query(&sql)
        .bind(cursor)
        .bind(limit)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "logical_node_query_failed",
            );
        }
    };
    let now = now_unix();
    let runtime = state.runtime.read().await;
    let mut nodes = Vec::with_capacity(rows.len());
    for row in &rows {
        let logical_id = row_i64(row, "logical_id").unwrap_or_default();
        nodes.push(LogicalNodeSummary {
            logical_id,
            logical_id_source: logical_id_source(&state.schema).to_owned(),
            display_name: row
                .try_get::<Option<String>, _>("display_name")
                .unwrap_or_default()
                .unwrap_or_default(),
            member_count: row_i64(row, "member_count").unwrap_or_default(),
            enabled_members: row_i64(row, "enabled_members").unwrap_or_default(),
            runtime: runtime.aggregate(logical_id, now),
        });
    }
    let next_cursor = if nodes.len() == limit as usize {
        nodes.last().map(|node| node.logical_id)
    } else {
        None
    };
    Json(LogicalNodesResponse {
        database_site: state.db_site.to_string(),
        read_only: read_only(&state),
        mapping: logical_id_source(&state.schema).to_owned(),
        count: nodes.len(),
        next_cursor,
        nodes,
    })
    .into_response()
}

async fn admin_fabric_logical_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<i64>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let projection = node_select_sql(&state.schema);
    let sql = format!(
        "SELECT * FROM ({projection}) AS node_projection \
         WHERE logical_id = ? ORDER BY id ASC LIMIT 500"
    );
    let rows = match sqlx::query(&sql).bind(logical_id).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "logical_node_query_failed",
            );
        }
    };
    if rows.is_empty() {
        return api_error(StatusCode::NOT_FOUND, "logical_node_not_found");
    }
    let members: Vec<NodeRow> = rows
        .iter()
        .map(|row| node_row_from_row(row, logical_id_source(&state.schema)))
        .collect();
    let enabled_members = members.iter().filter(|member| member.enabled).count() as i64;
    let display_name = members
        .first()
        .map(|member| member.name.clone())
        .unwrap_or_default();
    let now = now_unix();
    let runtime = state.runtime.read().await;
    let summary = LogicalNodeSummary {
        logical_id,
        logical_id_source: logical_id_source(&state.schema).to_owned(),
        display_name,
        member_count: members.len() as i64,
        enabled_members,
        runtime: runtime.aggregate(logical_id, now),
    };
    Json(LogicalNodeDetailResponse {
        database_site: state.db_site.to_string(),
        read_only: read_only(&state),
        node: summary,
        members,
        runtime_members: runtime.member_views(logical_id, now),
    })
    .into_response()
}

fn node_select_sql(schema: &SchemaSnapshot) -> String {
    let logical_column = logical_id_column(schema);
    let logical_expr = if let Some(column) = logical_column {
        format!("CAST(COALESCE(NULLIF(CAST(`{column}` AS SIGNED), 0), id) AS SIGNED) AS logical_id")
    } else {
        "id AS logical_id".to_owned()
    };
    let machine_expr = if schema.has_column("v2_server", "machine_id") {
        "CAST(`machine_id` AS SIGNED) AS machine_id"
    } else {
        "NULL AS machine_id"
    };
    let type_expr = if schema.has_column("v2_server", "type") {
        "CAST(`type` AS CHAR) AS node_type"
    } else {
        "NULL AS node_type"
    };
    let name_expr = if schema.has_column("v2_server", "name") {
        "CAST(`name` AS CHAR) AS name"
    } else {
        "NULL AS name"
    };
    let host_expr = if schema.has_column("v2_server", "host") {
        "CAST(`host` AS CHAR) AS host"
    } else {
        "NULL AS host"
    };
    let port_expr = if schema.has_column("v2_server", "port") {
        "CAST(`port` AS SIGNED) AS port"
    } else {
        "NULL AS port"
    };
    let server_port_expr = if schema.has_column("v2_server", "server_port") {
        "CAST(`server_port` AS SIGNED) AS server_port"
    } else {
        "NULL AS server_port"
    };
    let enabled_expr = if schema.has_column("v2_server", "enabled") {
        "CAST(`enabled` AS SIGNED) AS enabled"
    } else {
        "0 AS enabled"
    };
    let shown_expr = if schema.has_column("v2_server", "show") {
        "CAST(`show` AS SIGNED) AS shown"
    } else {
        "0 AS shown"
    };
    let sort_expr = if schema.has_column("v2_server", "sort") {
        "CAST(`sort` AS SIGNED) AS sort"
    } else {
        "0 AS sort"
    };
    let updated_expr = if schema.has_column("v2_server", "updated_at") {
        UPDATED_AT_UNIX_SQL.to_owned() + " AS updated_unix"
    } else {
        "NULL AS updated_unix".to_owned()
    };
    let groups_expr = if schema.has_column("v2_server", "group_ids") {
        "CAST(`group_ids` AS CHAR) AS node_group_ids"
    } else {
        "NULL AS node_group_ids"
    };
    format!(
        "SELECT id, {logical_expr}, {machine_expr}, {type_expr}, {name_expr}, {host_expr}, \
         {port_expr}, {server_port_expr}, {enabled_expr}, {shown_expr}, {sort_expr}, \
         {updated_expr}, {groups_expr} FROM v2_server"
    )
}

fn logical_id_column(schema: &SchemaSnapshot) -> Option<&'static str> {
    // `machine_id` identifies the physical VPS and must not win over an
    // explicit logical grouping field. Older XBoard schemas without `mcid`
    // commonly use `parent_id` or `server_id` for the display/logical node;
    // only fall back to `machine_id` when no grouping column exists at all.
    ["mcid", "parent_id", "server_id", "machine_id"]
        .into_iter()
        .find(|column| schema.has_column("v2_server", column))
}

fn logical_id_source(schema: &SchemaSnapshot) -> &'static str {
    logical_id_column(schema).unwrap_or("self_id")
}

fn node_row_from_row(row: &sqlx::mysql::MySqlRow, source: &str) -> NodeRow {
    NodeRow {
        id: row_i64(row, "id").unwrap_or_default(),
        logical_id: row_i64(row, "logical_id").unwrap_or_default(),
        logical_id_source: source.to_owned(),
        machine_id: row_i64(row, "machine_id"),
        node_type: row
            .try_get::<Option<String>, _>("node_type")
            .unwrap_or_default()
            .unwrap_or_else(|| "unknown".to_owned()),
        name: row
            .try_get::<Option<String>, _>("name")
            .unwrap_or_default()
            .unwrap_or_default(),
        host: row.try_get("host").unwrap_or_default(),
        port: row_i64(row, "port"),
        server_port: row_i64(row, "server_port"),
        enabled: row_i64(row, "enabled").unwrap_or_default() != 0,
        shown: row_i64(row, "shown").unwrap_or_default() != 0,
        sort: row_i64(row, "sort").unwrap_or_default(),
        updated_unix: row_i64(row, "updated_unix"),
    }
}

async fn read_node(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    id: i64,
) -> Result<Option<NodeRow>, sqlx::Error> {
    let sql = format!("{} WHERE id = ? LIMIT 1", node_select_sql(schema));
    let row = sqlx::query(&sql).bind(id).fetch_optional(pool).await?;
    Ok(row.map(|row| node_row_from_row(&row, logical_id_source(schema))))
}

fn resource_definition(
    resource: &str,
) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
    const USER_FIELDS: &[(&str, &str)] = &[
        ("email", "email"),
        ("uuid", "uuid"),
        ("plan_id", "plan_id"),
        ("transfer_enable", "transfer_enable"),
        ("u", "u"),
        ("d", "d"),
        ("banned", "banned"),
        ("expired_at", "expired_at"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    const ORDER_FIELDS: &[(&str, &str)] = &[
        ("trade_no", "trade_no"),
        ("user_id", "user_id"),
        ("plan_id", "plan_id"),
        ("total_amount", "total_amount"),
        ("status", "status"),
        ("commission_status", "commission_status"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    const PLAN_FIELDS: &[(&str, &str)] = &[
        ("name", "name"),
        ("transfer_enable", "transfer_enable"),
        ("monthly_price", "monthly_price"),
        ("annual_price", "annual_price"),
        ("renewal_price", "renewal_price"),
        ("capacity", "capacity"),
        ("show", "show"),
        ("sort", "sort"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    const COUPON_FIELDS: &[(&str, &str)] = &[
        ("code", "code"),
        ("name", "name"),
        ("type", "type"),
        ("value", "value"),
        ("show", "show"),
        ("limit_use", "limit_use"),
        ("limit_use_with_user", "limit_use_with_user"),
        ("limit_plan_ids", "limit_plan_ids"),
        ("limit_period", "limit_period"),
        ("started_at", "started_at"),
        ("ended_at", "ended_at"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    const INVITE_FIELDS: &[(&str, &str)] = &[
        ("code", "code"),
        ("user_id", "user_id"),
        ("status", "status"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ];
    match resource {
        "users" => Some(("v2_user", USER_FIELDS)),
        "subscriptions" => Some(("v2_user", USER_FIELDS)),
        "orders" => Some(("v2_order", ORDER_FIELDS)),
        "plans" => Some(("v2_plan", PLAN_FIELDS)),
        "coupons" => Some(("v2_coupon", COUPON_FIELDS)),
        "invites" => Some(("v2_invite_code", INVITE_FIELDS)),
        _ => None,
    }
}

async fn admin_resource(
    state: &AppState,
    headers: &HeaderMap,
    resource: &'static str,
    query: ResourceQuery,
) -> Response {
    if let Err(response) = require_session(headers, state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let Some((table, fields)) = resource_definition(resource) else {
        return api_error(StatusCode::NOT_FOUND, "resource_not_supported");
    };
    if !state.schema.has_table(table) || !state.schema.has_column(table, "id") {
        return api_error_owned(StatusCode::CONFLICT, format!("schema_missing_{table}"));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500) as i64;
    let cursor = query.cursor.unwrap_or(0);
    let mut select = String::from("SELECT id");
    for (alias, column) in fields {
        if state.schema.has_column(table, column) {
            select.push_str(&format!(", CAST(`{column}` AS CHAR) AS `{alias}`"));
        } else {
            select.push_str(&format!(", NULL AS `{alias}`"));
        }
    }
    let mut sql = format!("{select} FROM `{table}` WHERE id > ?");
    let has_search = query
        .search
        .as_ref()
        .is_some_and(|value| !value.trim().is_empty() && state.schema.has_column(table, "email"));
    if has_search {
        sql.push_str(" AND email LIKE ?");
    }
    sql.push_str(" ORDER BY id ASC LIMIT ?");
    let mut statement = sqlx::query(&sql).bind(cursor);
    if has_search {
        statement = statement.bind(format!("%{}%", query.search.unwrap_or_default().trim()));
    }
    let rows = match statement.bind(limit).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "resource_query_failed"),
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let id = row.try_get::<i64, _>("id").unwrap_or_default();
        let mut item = serde_json::Map::new();
        item.insert("id".to_owned(), json!(id));
        for (alias, _) in fields {
            let value = row.try_get::<Option<String>, _>(*alias).unwrap_or_default();
            item.insert(
                alias.to_string(),
                value.map_or(serde_json::Value::Null, |value| match *alias {
                    "banned" | "show" => json!(value == "1" || value.eq_ignore_ascii_case("true")),
                    "plan_id"
                    | "user_id"
                    | "transfer_enable"
                    | "u"
                    | "d"
                    | "capacity"
                    | "sort"
                    | "type"
                    | "limit_use"
                    | "limit_use_with_user"
                    | "status" => value
                        .parse::<i64>()
                        .map_or_else(|_| json!(value), |number| json!(number)),
                    _ => json!(value),
                }),
            );
        }
        items.push(serde_json::Value::Object(item));
    }
    let next_cursor = if items.len() == limit as usize {
        items
            .last()
            .and_then(|item| item.get("id"))
            .and_then(|id| id.as_i64())
    } else {
        None
    };
    Json(ResourceRowsResponse {
        database_site: state.db_site.to_string(),
        read_only: read_only(state),
        resource,
        count: items.len(),
        next_cursor,
        items,
    })
    .into_response()
}

fn admin_content_projection(schema: &SchemaSnapshot, table: &str) -> String {
    let text_column = if table == "v2_knowledge" {
        "body"
    } else {
        "content"
    };
    format!(
        "SELECT id, {language}, {category}, {title}, {text}, {sort}, {show}, {img_url}, {tags}, {created_at}, {updated_at} FROM `{table}`",
        language = user_column_for_table(schema, table, "language", "language"),
        category = user_column_for_table(schema, table, "category", "category"),
        title = user_column_for_table(schema, table, "title", "title"),
        text = user_column_for_table(schema, table, text_column, "content_text"),
        sort = user_column_for_table(schema, table, "sort", "sort"),
        show = user_column_for_table(schema, table, "show", "show"),
        img_url = user_column_for_table(schema, table, "img_url", "img_url"),
        tags = user_column_for_table(schema, table, "tags", "tags"),
        created_at = user_column_for_table(schema, table, "created_at", "created_at"),
        updated_at = user_column_for_table(schema, table, "updated_at", "updated_at"),
    )
}

fn admin_content_item(row: &MySqlRow) -> Value {
    json!({
        "id": json_number_or_string(row, "id"),
        "language": row_string(row, "language"),
        "category": row_string(row, "category"),
        "title": row_string(row, "title"),
        "content": row_string(row, "content_text"),
        "body": row_string(row, "content_text"),
        "sort": json_number_or_string(row, "sort"),
        "show": json_number_or_string(row, "show").as_i64().unwrap_or_default() != 0,
        "img_url": row_string(row, "img_url"),
        "tags": row_string(row, "tags"),
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at"),
    })
}

fn admin_content_schema_ready(schema: &SchemaSnapshot, table: &str) -> bool {
    let text_column = if table == "v2_knowledge" {
        "body"
    } else {
        "content"
    };
    schema.has_table(table)
        && schema.has_column(table, "id")
        && schema.has_column(table, "title")
        && schema.has_column(table, text_column)
}

async fn admin_content_page(
    state: &AppState,
    table: &str,
    query: &V2PageQuery,
) -> Result<Value, &'static str> {
    if !admin_content_schema_ready(&state.schema, table) {
        return Err("content_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return Err("database_not_ready");
    };
    let current = query.current.unwrap_or(1).clamp(1, 1_000_000) as i64;
    let per_page = query.page_size.unwrap_or(20).clamp(1, 500) as i64;
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("%{value}%"));
    let count_sql = if search.is_some() {
        format!("SELECT COUNT(*) AS count FROM `{table}` WHERE title LIKE ?")
    } else {
        format!("SELECT COUNT(*) AS count FROM `{table}`")
    };
    let mut count_query = sqlx::query(&count_sql);
    if let Some(search) = search.as_ref() {
        count_query = count_query.bind(search.clone());
    }
    let total = count_query
        .fetch_one(pool)
        .await
        .map_err(|_| "content_count_failed")
        .and_then(|row| row_i64(&row, "count").ok_or("content_count_failed"))?;
    let where_sql = if search.is_some() {
        " WHERE title LIKE ?"
    } else {
        ""
    };
    let sql = format!(
        "{}{where_sql} ORDER BY id DESC LIMIT ? OFFSET ?",
        admin_content_projection(&state.schema, table)
    );
    let mut request = sqlx::query(&sql);
    if let Some(search) = search {
        request = request.bind(search);
    }
    let offset = (current - 1).saturating_mul(per_page);
    let rows = request
        .bind(per_page)
        .bind(offset)
        .fetch_all(pool)
        .await
        .map_err(|_| "content_query_failed")?;
    let data = rows.iter().map(admin_content_item).collect::<Vec<_>>();
    Ok(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": if total <= 0 { 1 } else { (total + per_page - 1) / per_page },
        "data": data
    }))
}

async fn admin_content_show(state: &AppState, table: &str, id: i64) -> Result<Value, StatusCode> {
    if !admin_content_schema_ready(&state.schema, table) {
        return Err(StatusCode::CONFLICT);
    }
    let Some(pool) = state.db.as_ref() else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let sql = format!(
        "{} WHERE id = ? LIMIT 1",
        admin_content_projection(&state.schema, table)
    );
    match sqlx::query(&sql).bind(id).fetch_optional(pool).await {
        Ok(Some(row)) => Ok(admin_content_item(&row)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn admin_notice_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match admin_content_page(&state, "v2_notice", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_knowledge_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match admin_content_page(&state, "v2_knowledge", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_notice_show_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match admin_content_show(&state, "v2_notice", payload.id).await {
        Ok(value) => xboard_success(value),
        Err(status) => xboard_failure(status, "notice_not_found"),
    }
}

async fn admin_knowledge_show_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match admin_content_show(&state, "v2_knowledge", payload.id).await {
        Ok(value) => xboard_success(value),
        Err(status) => xboard_failure(status, "knowledge_not_found"),
    }
}

async fn admin_content_save(
    state: &AppState,
    actor: &Session,
    table: &str,
    payload: AdminContentSaveRequest,
) -> Response {
    if !state.write_enabled {
        return write_disabled_response(state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !admin_content_schema_ready(&state.schema, table) {
        return xboard_failure(StatusCode::CONFLICT, "content_schema_incompatible");
    }
    let text_column = if table == "v2_knowledge" {
        "body"
    } else {
        "content"
    };
    enum Bind {
        Text(String),
        Number(i64),
        Flag(bool),
    }
    let mut assignments = Vec::new();
    let mut binds = Vec::new();
    for (column, value, max) in [
        ("language", payload.language.clone(), 32),
        ("category", payload.category.clone(), 128),
        ("title", payload.title.clone(), 255),
        ("img_url", payload.img_url.clone(), 2048),
        ("tags", payload.tags.clone(), 4096),
    ] {
        if let Some(value) = value {
            if !state.schema.has_column(table, column) {
                continue;
            }
            let value = match validate_text(&value, column, max) {
                Ok(value) => value,
                Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
            };
            assignments.push(format!("`{column}` = ?"));
            binds.push(Bind::Text(value));
        }
    }
    let text = payload.content.clone().or(payload.body.clone());
    if let Some(value) = text {
        let value = match validate_text(&value, text_column, 256 * 1024) {
            Ok(value) => value,
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        };
        assignments.push(format!("`{text_column}` = ?"));
        binds.push(Bind::Text(value));
    }
    if let Some(value) = payload.sort {
        if !(-1_000_000..=1_000_000).contains(&value) {
            return xboard_failure(StatusCode::BAD_REQUEST, "sort_out_of_range");
        }
        if state.schema.has_column(table, "sort") {
            assignments.push("`sort` = ?".to_owned());
            binds.push(Bind::Number(value));
        }
    }
    if let Some(value) = payload.show
        && state.schema.has_column(table, "show")
    {
        assignments.push("`show` = ?".to_owned());
        binds.push(Bind::Flag(value));
    }
    let expected = payload.expected_updated_unix;
    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_content_update");
        }
        if state.schema.has_column(table, "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let mut sql = format!(
            "UPDATE `{table}` SET {} WHERE id = ?",
            assignments.join(", ")
        );
        if expected.is_some() && state.schema.has_column(table, "updated_at") {
            sql.push_str(" AND ");
            sql.push_str(UPDATED_AT_UNIX_SQL);
            sql.push_str(" = ?");
        }
        let mut query = sqlx::query(&sql);
        for bind in binds {
            query = match bind {
                Bind::Text(value) => query.bind(value),
                Bind::Number(value) => query.bind(value),
                Bind::Flag(value) => query.bind(value),
            };
        }
        query = query.bind(id);
        if state.schema.has_column(table, "updated_at")
            && let Some(expected) = expected
        {
            query = query.bind(expected);
        }
        match query.execute(pool).await {
            Ok(result) if result.rows_affected() == 1 => {
                record_audit(state, actor, "content.update", table, Some(id), "success").await;
                return xboard_success(json!(true));
            }
            Ok(_) => return xboard_failure(StatusCode::CONFLICT, "content_not_found_or_conflict"),
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "content_update_failed");
            }
        }
    }
    let title = payload.title.unwrap_or_default();
    let text = payload.content.or(payload.body).unwrap_or_default();
    if title.trim().is_empty() || text.trim().is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "content_title_and_body_required");
    }
    let mut columns = vec!["title", text_column];
    let mut values = vec!["?", "?"];
    let mut create_binds = vec![Bind::Text(title), Bind::Text(text)];
    for (column, value) in [
        ("language", payload.language.clone()),
        ("category", payload.category.clone()),
        ("img_url", payload.img_url.clone()),
        ("tags", payload.tags.clone()),
    ] {
        if let Some(value) = value.filter(|_| state.schema.has_column(table, column)) {
            columns.push(column);
            values.push("?");
            create_binds.push(Bind::Text(value));
        }
    }
    if state.schema.has_column(table, "sort") {
        columns.push("sort");
        values.push("?");
        create_binds.push(Bind::Number(payload.sort.unwrap_or_default()));
    }
    if state.schema.has_column(table, "show") {
        columns.push("show");
        values.push("?");
        create_binds.push(Bind::Flag(payload.show.unwrap_or(true)));
    }
    if state.schema.has_column(table, "created_at") {
        columns.push("created_at");
        values.push(epoch_or_now(&state.schema, table, "created_at"));
    }
    if state.schema.has_column(table, "updated_at") {
        columns.push("updated_at");
        values.push(epoch_or_now(&state.schema, table, "updated_at"));
    }
    let quoted_columns = columns
        .iter()
        .map(|column| format!("`{column}`"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO `{table}` ({quoted_columns}) VALUES ({})",
        values.join(",")
    );
    let mut query = sqlx::query(&sql);
    for bind in create_binds {
        query = match bind {
            Bind::Text(value) => query.bind(value),
            Bind::Number(value) => query.bind(value),
            Bind::Flag(value) => query.bind(value),
        };
    }
    match query.execute(pool).await {
        Ok(result) => {
            let id = result.last_insert_id() as i64;
            record_audit(state, actor, "content.create", table, Some(id), "success").await;
            xboard_success(json!({"id": id}))
        }
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "content_create_failed"),
    }
}

async fn admin_notice_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminContentSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_save(&state, &actor, "v2_notice", payload).await
}

async fn admin_knowledge_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminContentSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_save(&state, &actor, "v2_knowledge", payload).await
}

async fn admin_content_drop(state: &AppState, actor: &Session, table: &str, id: i64) -> Response {
    if !state.write_enabled {
        return write_disabled_response(state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !admin_content_schema_ready(&state.schema, table) {
        return xboard_failure(StatusCode::CONFLICT, "content_schema_incompatible");
    }
    match sqlx::query(&format!("DELETE FROM `{table}` WHERE id = ?"))
        .bind(id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(state, actor, "content.delete", table, Some(id), "success").await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "content_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "content_delete_failed"),
    }
}

async fn admin_notice_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_drop(&state, &actor, "v2_notice", payload.id).await
}

async fn admin_knowledge_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_drop(&state, &actor, "v2_knowledge", payload.id).await
}

async fn admin_content_sort(
    state: &AppState,
    actor: &Session,
    table: &str,
    payload: AdminSortIdsRequest,
) -> Response {
    if !state.write_enabled {
        return write_disabled_response(state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if payload.ids.is_empty() || payload.ids.len() > 500 || payload.ids.iter().any(|id| *id <= 0) {
        return xboard_failure(StatusCode::BAD_REQUEST, "sort_ids_invalid");
    }
    if !state.schema.has_table(table) || !state.schema.has_column(table, "sort") {
        return xboard_failure(StatusCode::CONFLICT, "content_sort_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "sort_begin_failed"),
    };
    for (index, id) in payload.ids.iter().enumerate() {
        if sqlx::query(&format!("UPDATE `{table}` SET sort = ? WHERE id = ?"))
            .bind(index as i64)
            .bind(id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "content_sort_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "content_sort_commit_failed",
        );
    }
    record_audit(state, actor, "content.sort", table, None, "success").await;
    xboard_success(json!(true))
}

async fn admin_notice_sort_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminSortIdsRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_sort(&state, &actor, "v2_notice", payload).await
}

async fn admin_knowledge_sort_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminSortIdsRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    admin_content_sort(&state, &actor, "v2_knowledge", payload).await
}

async fn admin_knowledge_categories_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_knowledge") {
        return xboard_success(json!([]));
    }
    match sqlx::query("SELECT DISTINCT category FROM v2_knowledge ORDER BY category ASC")
        .fetch_all(pool)
        .await
    {
        Ok(rows) => xboard_success(json!(
            rows.iter()
                .filter_map(|row| row_string(row, "category"))
                .collect::<Vec<_>>()
        )),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "knowledge_category_query_failed",
        ),
    }
}

async fn admin_ticket_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let current = query.current.unwrap_or(1).clamp(1, 1_000_000) as i64;
    let per_page = query.page_size.unwrap_or(20).clamp(1, 500) as i64;
    let total = sqlx::query("SELECT COUNT(*) AS count FROM v2_ticket")
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or_default();
    let rows = match sqlx::query(
        "SELECT id, user_id, subject, level, status, reply_status, last_reply_user_id, created_at, updated_at FROM v2_ticket ORDER BY id DESC LIMIT ? OFFSET ?",
    )
    .bind(per_page)
    .bind((current - 1).saturating_mul(per_page))
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_query_failed"),
    };
    xboard_success(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": if total <= 0 { 1 } else { (total + per_page - 1) / per_page },
        "data": rows.iter().map(ticket_json).collect::<Vec<_>>()
    }))
}

async fn admin_ticket_reply_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<TicketMessageRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let message = match validate_text(&payload.message, "message", 16 * 1024) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "ticket_message_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_begin_failed"),
    };
    let ticket =
        match sqlx::query("SELECT id, status FROM v2_ticket WHERE id = ? LIMIT 1 FOR UPDATE")
            .bind(payload.id)
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "ticket_not_found"),
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_query_failed");
            }
        };
    if row_i64(&ticket, "status").unwrap_or_default() != 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "ticket_closed");
    }
    let message_sql = format!(
        "INSERT INTO v2_ticket_message (user_id, ticket_id, message, created_at, updated_at) VALUES (?, ?, ?, {}, {})",
        epoch_or_now(&state.schema, "v2_ticket_message", "created_at"),
        epoch_or_now(&state.schema, "v2_ticket_message", "updated_at")
    );
    if sqlx::query(&message_sql)
        .bind(actor.user_id)
        .bind(payload.id)
        .bind(message)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ticket_message_create_failed",
        );
    }
    let update_sql = format!(
        "UPDATE v2_ticket SET reply_status = 1, last_reply_user_id = ?, {} WHERE id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    if sqlx::query(&update_sql)
        .bind(actor.user_id)
        .bind(payload.id)
        .execute(&mut *tx)
        .await
        .is_err()
        || tx.commit().await.is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_update_failed");
    }
    record_audit(
        &state,
        &actor,
        "ticket.admin_reply",
        "v2_ticket",
        Some(payload.id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_ticket_close_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<TicketIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !ticket_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "ticket_schema_incompatible");
    }
    let sql = format!(
        "UPDATE v2_ticket SET status = 1, {} WHERE id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    match sqlx::query(&sql).bind(payload.id).execute(pool).await {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "ticket.admin_close",
                "v2_ticket",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "ticket_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "ticket_close_failed"),
    }
}

async fn v2_resource_page(
    state: &AppState,
    resource: &'static str,
    query: &V2PageQuery,
) -> Result<Value, &'static str> {
    let Some(pool) = state.db.as_ref() else {
        return Err("database_not_ready");
    };
    let Some((table, fields)) = resource_definition(resource) else {
        return Err("resource_not_supported");
    };
    if !state.schema.has_table(table) || !state.schema.has_column(table, "id") {
        return Err("resource_schema_incompatible");
    }
    let current = query.current.unwrap_or(1).clamp(1, 1_000_000) as i64;
    let per_page = query.page_size.unwrap_or(20).clamp(1, 500) as i64;
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && state.schema.has_column(table, "email"))
        .map(|value| format!("%{value}%"));
    let count_sql = if search.is_some() {
        format!("SELECT COUNT(*) AS count FROM `{table}` WHERE email LIKE ?")
    } else {
        format!("SELECT COUNT(*) AS count FROM `{table}`")
    };
    let mut count_query = sqlx::query(&count_sql);
    if let Some(search) = search.as_ref() {
        count_query = count_query.bind(search.clone());
    }
    let total = count_query
        .fetch_one(pool)
        .await
        .map_err(|_| "resource_count_failed")
        .and_then(|row| row_i64(&row, "count").ok_or("resource_count_failed"))?;
    let mut select = String::from("SELECT id");
    for (alias, column) in fields {
        if state.schema.has_column(table, column) {
            select.push_str(&format!(", CAST(`{column}` AS CHAR) AS `{alias}`"));
        } else {
            select.push_str(&format!(", NULL AS `{alias}`"));
        }
    }
    let where_sql = if search.is_some() {
        " WHERE email LIKE ?"
    } else {
        ""
    };
    let sql = format!("{select} FROM `{table}`{where_sql} ORDER BY id ASC LIMIT ? OFFSET ?");
    let mut statement = sqlx::query(&sql);
    if let Some(search) = search {
        statement = statement.bind(search);
    }
    let offset = (current - 1).saturating_mul(per_page);
    let rows = statement
        .bind(per_page)
        .bind(offset)
        .fetch_all(pool)
        .await
        .map_err(|_| "resource_query_failed")?;
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let id = row.try_get::<i64, _>("id").unwrap_or_default();
        let mut item = serde_json::Map::new();
        item.insert("id".to_owned(), json!(id));
        for (alias, _) in fields {
            let value = row.try_get::<Option<String>, _>(*alias).unwrap_or_default();
            item.insert(
                (*alias).to_owned(),
                value.map_or(Value::Null, |value| match *alias {
                    "banned" | "show" => json!(value == "1" || value.eq_ignore_ascii_case("true")),
                    "plan_id"
                    | "user_id"
                    | "transfer_enable"
                    | "u"
                    | "d"
                    | "capacity"
                    | "sort"
                    | "type"
                    | "limit_use"
                    | "limit_use_with_user"
                    | "status" => value
                        .parse::<i64>()
                        .map_or_else(|_| json!(value), |number| json!(number)),
                    _ => json!(value),
                }),
            );
        }
        items.push(Value::Object(item));
    }
    let last_page = if total <= 0 {
        1
    } else {
        (total + per_page - 1) / per_page
    };
    Ok(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": last_page,
        "data": items
    }))
}

async fn admin_user_info_by_id_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminIdQuery>,
) -> Response {
    let _ = _secure;
    let Some(id) = query.id else {
        return xboard_failure(StatusCode::BAD_REQUEST, "user_id_required");
    };
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match read_user_row(pool, &state.schema, id).await {
        Ok(Some(row)) => xboard_success(user_json(&row, false)),
        Ok(None) => xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_query_failed"),
    }
}

async fn admin_user_info_by_id_post_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    admin_user_info_by_id_v2_path(
        State(state),
        headers,
        Path(_secure),
        Query(AdminIdQuery {
            id: Some(payload.id),
        }),
    )
    .await
}

async fn admin_user_reset_secret_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_user") || !state.schema.has_column("v2_user", "token") {
        return xboard_failure(StatusCode::CONFLICT, "user_token_schema_incompatible");
    }
    let token = Uuid::new_v4().simple().to_string();
    let sql = if state.schema.has_column("v2_user", "updated_at") {
        format!(
            "UPDATE v2_user SET token = ?, {} WHERE id = ?",
            UPDATED_AT_ASSIGNMENT_SQL
        )
    } else {
        "UPDATE v2_user SET token = ? WHERE id = ?".to_owned()
    };
    match sqlx::query(&sql)
        .bind(&token)
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "user.reset_secret",
                "v2_user",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!({"id": payload.id, "token": token}))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "user_reset_secret_failed",
        ),
    }
}

async fn admin_user_destroy_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_user") {
        return xboard_failure(StatusCode::CONFLICT, "user_schema_incompatible");
    }
    if state.schema.has_table("v2_order") && state.schema.has_column("v2_order", "user_id") {
        let used = sqlx::query("SELECT COUNT(*) AS count FROM v2_order WHERE user_id = ?")
            .bind(payload.id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
        if used > 0 {
            return xboard_failure(StatusCode::CONFLICT, "user_has_orders");
        }
    }
    match sqlx::query("DELETE FROM v2_user WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "user.destroy",
                "v2_user",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_destroy_failed"),
    }
}

async fn admin_user_set_invite_user_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminInviteUserRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_user", "invite_user_id") {
        return xboard_failure(StatusCode::CONFLICT, "invite_user_id_not_supported");
    }
    if payload.invite_user_id == Some(payload.id)
        || payload.invite_user_id.is_some_and(|id| id <= 0)
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "invite_user_id_invalid");
    }
    let sql = if state.schema.has_column("v2_user", "updated_at") {
        format!(
            "UPDATE v2_user SET invite_user_id = ?, {} WHERE id = ?",
            UPDATED_AT_ASSIGNMENT_SQL
        )
    } else {
        "UPDATE v2_user SET invite_user_id = ? WHERE id = ?".to_owned()
    };
    match sqlx::query(&sql)
        .bind(payload.invite_user_id)
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "user.set_invite",
                "v2_user",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!({"id": payload.id, "invite_user_id": payload.invite_user_id}))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "user_invite_update_failed",
        ),
    }
}

fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

async fn admin_user_dump_csv_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let fields = [
        "id",
        "email",
        "u",
        "d",
        "transfer_enable",
        "expired_at",
        "banned",
    ];
    if !state.schema.has_table("v2_user") {
        return xboard_failure(StatusCode::CONFLICT, "user_schema_incompatible");
    }
    let projection = fields
        .iter()
        .map(|column| {
            if state.schema.has_column("v2_user", column) {
                format!("CAST({column} AS CHAR) AS {column}")
            } else {
                format!("NULL AS {column}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let limit = query.page_size.unwrap_or(5_000).clamp(1, 5_000) as i64;
    let offset = query
        .current
        .unwrap_or(1)
        .saturating_sub(1)
        .saturating_mul(limit as u64) as i64;
    let rows = match sqlx::query(&format!(
        "SELECT {projection} FROM v2_user ORDER BY id ASC LIMIT ? OFFSET ?"
    ))
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "user_export_failed"),
    };
    let mut csv = String::from("id,email,upload,download,transfer_enable,expired_at,banned\n");
    for row in rows {
        csv.push_str(
            &[
                row_string(&row, "id").unwrap_or_default(),
                row_string(&row, "email").unwrap_or_default(),
                row_string(&row, "u").unwrap_or_default(),
                row_string(&row, "d").unwrap_or_default(),
                row_string(&row, "transfer_enable").unwrap_or_default(),
                row_string(&row, "expired_at").unwrap_or_default(),
                row_string(&row, "banned").unwrap_or_default(),
            ]
            .iter()
            .map(|value| csv_escape(value))
            .collect::<Vec<_>>()
            .join(","),
        );
        csv.push('\n');
    }
    let mut response = csv.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=7board-users.csv"),
    );
    response
}

async fn admin_user_send_mail_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "mail_not_configured")
}

async fn admin_user_generate_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(
        StatusCode::NOT_IMPLEMENTED,
        "user_generation_requires_explicit_account_policy",
    )
}

async fn admin_order_detail_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminOrderDetailQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_order") {
        return xboard_failure(StatusCode::CONFLICT, "order_schema_incompatible");
    }
    let mut conditions = Vec::new();
    if query.id.is_some() {
        conditions.push("id = ?");
    }
    if query.trade_no.is_some() {
        conditions.push("trade_no = ?");
    }
    if conditions.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "order_id_or_trade_no_required");
    }
    let sql = format!(
        "{} WHERE {} LIMIT 1",
        order_projection_sql(&state.schema),
        conditions.join(" AND ")
    );
    let mut statement = sqlx::query(&sql);
    if let Some(id) = query.id {
        statement = statement.bind(id);
    }
    if let Some(trade_no) = query.trade_no {
        statement = statement.bind(trade_no);
    }
    match statement.fetch_optional(pool).await {
        Ok(Some(row)) => xboard_success(order_json(&row, None, None)),
        Ok(None) => xboard_failure(StatusCode::NOT_FOUND, "order_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_query_failed"),
    }
}

async fn admin_order_assign_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminOrderAssignRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_order", "invite_user_id") {
        return xboard_failure(StatusCode::CONFLICT, "order_assignment_not_supported");
    }
    if payload.trade_no.trim().is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "trade_no_required");
    }
    if payload.invite_user_id.is_some_and(|id| id <= 0) {
        return xboard_failure(StatusCode::BAD_REQUEST, "invite_user_id_invalid");
    }
    let sql = if state.schema.has_column("v2_order", "updated_at") {
        format!(
            "UPDATE v2_order SET invite_user_id = ?, {} WHERE trade_no = ?",
            UPDATED_AT_ASSIGNMENT_SQL
        )
    } else {
        "UPDATE v2_order SET invite_user_id = ? WHERE trade_no = ?".to_owned()
    };
    match sqlx::query(&sql)
        .bind(payload.invite_user_id)
        .bind(payload.trade_no.trim())
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(&state, &actor, "order.assign", "v2_order", None, "success").await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "order_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "order_assign_failed"),
    }
}

async fn admin_user_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match v2_resource_page(&state, "users", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_order_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match v2_resource_page(&state, "orders", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_nodes_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    // XBoard's manage page calls this endpoint without pagination and expects
    // the complete node snapshot. Keep an explicit upper bound for safety,
    // while allowing the large-node admin view to render in one request.
    let limit = query.page_size.unwrap_or(5_000).clamp(1, 5_000) as i64;
    let offset = query
        .current
        .unwrap_or(1)
        .saturating_sub(1)
        .saturating_mul(limit as u64) as i64;
    let sql = format!(
        "{} ORDER BY id ASC LIMIT ? OFFSET ?",
        node_select_sql(&state.schema)
    );
    let rows = match sqlx::query(&sql)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "node_query_failed"),
    };
    let nodes = rows
        .iter()
        .map(|row| {
            let node = node_row_from_row(row, logical_id_source(&state.schema));
            json!({
                "id": node.id,
                "type": node.node_type,
                "name": node.name,
                "host": node.host,
                "port": node.port,
                "server_port": node.server_port,
                "enabled": node.enabled,
                "show": node.shown,
                "sort": node.sort,
                "machine_id": node.machine_id,
                "logical_id": node.logical_id
            })
        })
        .collect::<Vec<_>>();
    xboard_success(json!(nodes))
}

fn admin_machine_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_server_machine")
        && ["id", "name", "token", "is_active"]
            .into_iter()
            .all(|column| schema.has_column("v2_server_machine", column))
}

fn admin_machine_projection(schema: &SchemaSnapshot) -> String {
    format!(
        "SELECT id, {name}, {notes}, {is_active}, {last_seen_at}, {load_status}, {created_at}, {updated_at} FROM `v2_server_machine`",
        name = user_column_for_table(schema, "v2_server_machine", "name", "machine_name"),
        notes = user_column_for_table(schema, "v2_server_machine", "notes", "machine_notes"),
        is_active = user_column_for_table(
            schema,
            "v2_server_machine",
            "is_active",
            "machine_is_active"
        ),
        last_seen_at = user_column_for_table(
            schema,
            "v2_server_machine",
            "last_seen_at",
            "machine_last_seen_at"
        ),
        load_status = user_column_for_table(
            schema,
            "v2_server_machine",
            "load_status",
            "machine_load_status"
        ),
        created_at = user_column_for_table(
            schema,
            "v2_server_machine",
            "created_at",
            "machine_created_at"
        ),
        updated_at = user_column_for_table(
            schema,
            "v2_server_machine",
            "updated_at",
            "machine_updated_at"
        ),
    )
}

fn admin_machine_item(row: &MySqlRow, servers_count: i64) -> Value {
    let load_status = row_string(row, "machine_load_status")
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .unwrap_or(Value::Null);
    json!({
        "id": json_number_or_string(row, "id"),
        "name": row_string(row, "machine_name"),
        "notes": row_string(row, "machine_notes"),
        "is_active": json_number_or_string(row, "machine_is_active").as_i64().unwrap_or_default() != 0,
        "last_seen_at": json_number_or_string(row, "machine_last_seen_at"),
        "load_status": load_status,
        "servers_count": servers_count,
        "created_at": json_number_or_string(row, "machine_created_at"),
        "updated_at": json_number_or_string(row, "machine_updated_at"),
    })
}

fn admin_machine_panel_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.contains('\''))
        .unwrap_or("panel.example.com");
    format!("https://{host}")
}

fn admin_machine_install_command(headers: &HeaderMap, machine_id: i64, token: &str) -> String {
    format!(
        "curl -fsSL https://raw.githubusercontent.com/cedar2025/xboard-node/dev/install.sh | sudo bash -s -- --mode machine --panel '{}' --token '{}' --machine-id {}",
        admin_machine_panel_url(headers).replace('\'', "'\\''"),
        token.replace('\'', "'\\''"),
        machine_id
    )
}

async fn admin_server_machine_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let rows = match sqlx::query(&format!(
        "{} ORDER BY id ASC",
        admin_machine_projection(&state.schema)
    ))
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_query_failed"),
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row_i64(&row, "id").unwrap_or_default();
        let servers_count =
            sqlx::query("SELECT COUNT(*) AS count FROM v2_server WHERE machine_id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .ok()
                .and_then(|count| row_i64(&count, "count"))
                .unwrap_or_default();
        items.push(admin_machine_item(&row, servers_count));
    }
    xboard_success(Value::Array(items))
}

async fn admin_server_machine_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminMachineSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    enum Bind {
        Text(String),
        Flag(bool),
    }
    let mut assignments = Vec::new();
    let mut binds = Vec::new();
    if let Some(name) = payload.name.clone() {
        let name = match validate_text(&name, "name", 255) {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "machine_name_required"),
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        };
        if !state.schema.has_column("v2_server_machine", "name") {
            return xboard_failure(StatusCode::CONFLICT, "schema_missing_machine_name");
        }
        assignments.push("`name` = ?".to_owned());
        binds.push(Bind::Text(name));
    }
    if let Some(notes) = payload.notes.clone() {
        let notes = match validate_text(&notes, "notes", 16 * 1024) {
            Ok(value) => value,
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        };
        if state.schema.has_column("v2_server_machine", "notes") {
            assignments.push("`notes` = ?".to_owned());
            binds.push(Bind::Text(notes));
        }
    }
    if let Some(is_active) = payload.is_active {
        assignments.push("`is_active` = ?".to_owned());
        binds.push(Bind::Flag(is_active));
    }
    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_machine_update");
        }
        if state.schema.has_column("v2_server_machine", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let sql = format!(
            "UPDATE `v2_server_machine` SET {} WHERE id = ?",
            assignments.join(", ")
        );
        let mut query = sqlx::query(&sql);
        for bind in binds {
            query = match bind {
                Bind::Text(value) => query.bind(value),
                Bind::Flag(value) => query.bind(value),
            };
        }
        let result = match query.bind(id).execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_update_failed");
            }
        };
        if result.rows_affected() != 1 {
            return xboard_failure(StatusCode::NOT_FOUND, "machine_not_found");
        }
        record_audit(
            &state,
            &actor,
            "machine.update",
            "v2_server_machine",
            Some(id),
            "success",
        )
        .await;
        return xboard_success(json!(true));
    }
    let Some(name) = payload.name else {
        return xboard_failure(StatusCode::BAD_REQUEST, "machine_name_required");
    };
    let name = match validate_text(&name, "name", 255) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "machine_name_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let token = Uuid::new_v4().simple().to_string();
    let mut columns = vec!["name", "token"];
    let mut values = vec!["?", "?"];
    let mut create_binds = vec![Bind::Text(name), Bind::Text(token.clone())];
    if state.schema.has_column("v2_server_machine", "notes") {
        columns.push("notes");
        values.push("?");
        create_binds.push(Bind::Text(payload.notes.unwrap_or_default()));
    }
    if state.schema.has_column("v2_server_machine", "is_active") {
        columns.push("is_active");
        values.push("?");
        create_binds.push(Bind::Flag(payload.is_active.unwrap_or(true)));
    }
    if state.schema.has_column("v2_server_machine", "created_at") {
        columns.push("created_at");
        values.push(epoch_or_now(
            &state.schema,
            "v2_server_machine",
            "created_at",
        ));
    }
    if state.schema.has_column("v2_server_machine", "updated_at") {
        columns.push("updated_at");
        values.push(epoch_or_now(
            &state.schema,
            "v2_server_machine",
            "updated_at",
        ));
    }
    let quoted_columns = columns
        .iter()
        .map(|column| format!("`{column}`"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO `v2_server_machine` ({quoted_columns}) VALUES ({})",
        values.join(",")
    );
    let mut query = sqlx::query(&sql);
    for bind in create_binds {
        query = match bind {
            Bind::Text(value) => query.bind(value),
            Bind::Flag(value) => query.bind(value),
        };
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_create_failed");
        }
    };
    let id = result.last_insert_id() as i64;
    record_audit(
        &state,
        &actor,
        "machine.create",
        "v2_server_machine",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!({
        "id": id,
        "token": token,
        "install_command": admin_machine_install_command(&headers, id, &token)
    }))
}

async fn admin_server_machine_reset_token_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let token = Uuid::new_v4().simple().to_string();
    let result = sqlx::query("UPDATE `v2_server_machine` SET `token` = ? WHERE id = ?")
        .bind(&token)
        .bind(payload.id)
        .execute(pool)
        .await;
    match result {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "machine.reset_token",
                "v2_server_machine",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!({"token": token}))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "machine_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "machine_token_update_failed",
        ),
    }
}

async fn admin_server_machine_get_token_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminMachineIdQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(id) = query.id.or(query.machine_id) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("SELECT token FROM `v2_server_machine` WHERE id = ? LIMIT 1")
        .bind(id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => xboard_success(json!({"token": row_string(&row, "token")})),
        Ok(None) => xboard_failure(StatusCode::NOT_FOUND, "machine_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "machine_token_query_failed",
        ),
    }
}

async fn admin_server_machine_install_command_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminMachineIdQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(id) = query.id.or(query.machine_id) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("SELECT token FROM `v2_server_machine` WHERE id = ? LIMIT 1")
        .bind(id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => {
            let Some(token) = row_string(&row, "token") else {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_token_invalid");
            };
            xboard_success(json!({"command": admin_machine_install_command(&headers, id, &token)}))
        }
        Ok(None) => xboard_failure(StatusCode::NOT_FOUND, "machine_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "machine_token_query_failed",
        ),
    }
}

async fn admin_server_machine_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_machine_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "machine_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "machine_delete_begin_failed",
            );
        }
    };
    if sqlx::query("UPDATE `v2_server` SET `machine_id` = NULL WHERE `machine_id` = ?")
        .bind(payload.id)
        .execute(&mut *transaction)
        .await
        .is_err()
    {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_detach_failed");
    }
    let deleted = match sqlx::query("DELETE FROM `v2_server_machine` WHERE id = ?")
        .bind(payload.id)
        .execute(&mut *transaction)
        .await
    {
        Ok(result) => result.rows_affected(),
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "machine_delete_failed");
        }
    };
    if transaction.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "machine_delete_commit_failed",
        );
    }
    if deleted == 0 {
        return xboard_failure(StatusCode::NOT_FOUND, "machine_not_found");
    }
    record_audit(
        &state,
        &actor,
        "machine.delete",
        "v2_server_machine",
        Some(payload.id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_server_machine_nodes_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminMachineIdQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(machine_id) = query.id.or(query.machine_id) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_server") || !state.schema.has_column("v2_server", "machine_id") {
        return xboard_failure(StatusCode::CONFLICT, "server_machine_schema_incompatible");
    }
    let rows = match sqlx::query(&format!(
        "{} WHERE machine_id = ? ORDER BY sort ASC, id ASC",
        node_select_sql(&state.schema)
    ))
    .bind(machine_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "machine_nodes_query_failed",
            );
        }
    };
    xboard_success(Value::Array(
        rows.iter()
            .map(|row| {
                let node = node_row_from_row(row, logical_id_source(&state.schema));
                json!({"id":node.id,"name":node.name,"type":node.node_type,"host":node.host,"port":node.port,"show":node.shown,"enabled":node.enabled,"sort":node.sort})
            })
            .collect(),
    ))
}

async fn admin_server_machine_history_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminMachineIdQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(machine_id) = query.id.or(query.machine_id) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    if !state.schema.has_table("v2_server_machine_load_history") {
        return xboard_success(Value::Array(Vec::new()));
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let limit = query.limit.unwrap_or(60).clamp(10, 1440);
    let range_hours = query.range_hours.unwrap_or(24).clamp(1, 24);
    let mut sql = "SELECT cpu, mem_total, mem_used, disk_total, disk_used, net_in_speed, net_out_speed, recorded_at FROM `v2_server_machine_load_history` WHERE machine_id = ?".to_owned();
    sql.push_str(" AND recorded_at >= ? ORDER BY recorded_at DESC LIMIT ?");
    let since = now_unix().saturating_sub((range_hours as u64) * 3600) as i64;
    let rows = match sqlx::query(&sql)
        .bind(machine_id)
        .bind(since)
        .bind(limit)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "machine_history_query_failed",
            );
        }
    };
    let mut items = rows
        .iter()
        .map(|row| {
            json!({
                "cpu": row_string(row,"cpu").and_then(|v| v.parse::<f64>().ok()).map_or(Value::Null, |v| json!(v)),
                "mem_total": json_number_or_string(row,"mem_total"),
                "mem_used": json_number_or_string(row,"mem_used"),
                "disk_total": json_number_or_string(row,"disk_total"),
                "disk_used": json_number_or_string(row,"disk_used"),
                "net_in_speed": row_string(row,"net_in_speed").and_then(|v| v.parse::<f64>().ok()).map_or(Value::Null, |v| json!(v)),
                "net_out_speed": row_string(row,"net_out_speed").and_then(|v| v.parse::<f64>().ok()).map_or(Value::Null, |v| json!(v)),
                "recorded_at": json_number_or_string(row,"recorded_at"),
            })
        })
        .collect::<Vec<_>>();
    items.reverse();
    xboard_success(Value::Array(items))
}

fn admin_server_group_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_server_group")
        && ["id", "name"]
            .into_iter()
            .all(|column| schema.has_column("v2_server_group", column))
}

async fn admin_server_group_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !admin_server_group_schema_ready(&state.schema) {
        return xboard_success(Value::Array(Vec::new()));
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let groups = match sqlx::query(
        "SELECT id, CAST(name AS CHAR) AS name FROM `v2_server_group` ORDER BY id DESC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(groups) => groups,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "group_query_failed"),
    };
    let mut server_counts = HashMap::<i64, i64>::new();
    if state.schema.has_table("v2_server")
        && state.schema.has_column("v2_server", "group_ids")
        && let Ok(rows) = sqlx::query("SELECT CAST(group_ids AS CHAR) AS group_ids FROM v2_server")
            .fetch_all(pool)
            .await
    {
        for row in rows {
            for id in flash_group_ids(&Value::String(
                row_string(&row, "group_ids").unwrap_or_default(),
            )) {
                *server_counts.entry(id).or_default() += 1;
            }
        }
    }
    let mut user_counts = HashMap::<i64, i64>::new();
    if state.schema.has_table("v2_user")
        && state.schema.has_column("v2_user", "group_id")
        && let Ok(rows) =
            sqlx::query("SELECT group_id, COUNT(*) AS count FROM v2_user GROUP BY group_id")
                .fetch_all(pool)
                .await
    {
        for row in rows {
            if let Some(id) = row_i64(&row, "group_id") {
                user_counts.insert(id, row_i64(&row, "count").unwrap_or_default());
            }
        }
    }
    xboard_success(Value::Array(groups.iter().map(|row| {
        let id = row_i64(row, "id").unwrap_or_default();
        json!({"id":id,"name":row_string(row,"name").unwrap_or_default(),"server_count":server_counts.get(&id).copied().unwrap_or_default(),"users_count":user_counts.get(&id).copied().unwrap_or_default()})
    }).collect()))
}

async fn admin_server_group_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGroupSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_server_group_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "group_schema_incompatible");
    }
    let Some(name) = payload.name else {
        return xboard_failure(StatusCode::BAD_REQUEST, "group_name_required");
    };
    let name = match validate_text(&name, "name", 255) {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "group_name_required"),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if let Some(id) = payload.id {
        let mut sql = "UPDATE `v2_server_group` SET `name` = ?".to_owned();
        if state.schema.has_column("v2_server_group", "updated_at") {
            sql.push_str(", ");
            sql.push_str(UPDATED_AT_ASSIGNMENT_SQL);
        }
        sql.push_str(" WHERE id = ?");
        match sqlx::query(&sql).bind(name).bind(id).execute(pool).await {
            Ok(result) if result.rows_affected() == 1 => {
                record_audit(
                    &state,
                    &actor,
                    "group.update",
                    "v2_server_group",
                    Some(id),
                    "success",
                )
                .await;
                xboard_success(json!(true))
            }
            Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "group_not_found"),
            Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "group_update_failed"),
        }
    } else {
        let mut columns = vec!["name"];
        let mut values = vec!["?"];
        let mut binds = vec![name];
        if state.schema.has_column("v2_server_group", "created_at") {
            columns.push("created_at");
            values.push(epoch_or_now(&state.schema, "v2_server_group", "created_at"));
        }
        if state.schema.has_column("v2_server_group", "updated_at") {
            columns.push("updated_at");
            values.push(epoch_or_now(&state.schema, "v2_server_group", "updated_at"));
        }
        let columns = columns
            .iter()
            .map(|column| format!("`{column}`"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "INSERT INTO `v2_server_group` ({columns}) VALUES ({})",
            values.join(",")
        );
        match sqlx::query(&sql).bind(binds.remove(0)).execute(pool).await {
            Ok(result) => {
                let id = result.last_insert_id() as i64;
                record_audit(
                    &state,
                    &actor,
                    "group.create",
                    "v2_server_group",
                    Some(id),
                    "success",
                )
                .await;
                xboard_success(json!({"id":id}))
            }
            Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "group_create_failed"),
        }
    }
}

async fn admin_server_group_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_server_group_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "group_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if state.schema.has_table("v2_server")
        && state.schema.has_column("v2_server", "group_ids")
        && let Ok(rows) = sqlx::query("SELECT CAST(group_ids AS CHAR) AS group_ids FROM v2_server")
            .fetch_all(pool)
            .await
        && rows.iter().any(|row| {
            flash_group_ids(&Value::String(
                row_string(row, "group_ids").unwrap_or_default(),
            ))
            .contains(&payload.id)
        })
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "group_in_use_by_server");
    }
    if state.schema.has_table("v2_plan")
        && state.schema.has_column("v2_plan", "group_id")
        && sqlx::query("SELECT id FROM v2_plan WHERE group_id = ? LIMIT 1")
            .bind(payload.id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "group_in_use_by_plan");
    }
    if state.schema.has_table("v2_user")
        && state.schema.has_column("v2_user", "group_id")
        && sqlx::query("SELECT id FROM v2_user WHERE group_id = ? LIMIT 1")
            .bind(payload.id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "group_in_use_by_user");
    }
    match sqlx::query("DELETE FROM `v2_server_group` WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "group.delete",
                "v2_server_group",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "group_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "group_delete_failed"),
    }
}

fn admin_server_route_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_server_route")
        && ["id", "remarks", "match", "action"]
            .into_iter()
            .all(|column| schema.has_column("v2_server_route", column))
}

fn admin_server_route_item(row: &MySqlRow) -> Value {
    json!({
        "id": json_number_or_string(row,"id"),
        "remarks": row_string(row,"route_remarks").unwrap_or_default(),
        "match": row_string(row,"route_match").and_then(|value| serde_json::from_str::<Value>(&value).ok()).unwrap_or_else(|| json!([])),
        "action": row_string(row,"route_action").unwrap_or_default(),
        "action_value": row_string(row,"route_action_value"),
        "created_at": json_number_or_string(row,"route_created_at"),
        "updated_at": json_number_or_string(row,"route_updated_at"),
    })
}

fn admin_server_route_projection(schema: &SchemaSnapshot) -> String {
    format!(
        "SELECT id, {remarks}, {match_value}, {action}, {action_value}, {created_at}, {updated_at} FROM `v2_server_route`",
        remarks = user_column_for_table(schema, "v2_server_route", "remarks", "route_remarks"),
        match_value = user_column_for_table(schema, "v2_server_route", "match", "route_match"),
        action = user_column_for_table(schema, "v2_server_route", "action", "route_action"),
        action_value = user_column_for_table(
            schema,
            "v2_server_route",
            "action_value",
            "route_action_value"
        ),
        created_at =
            user_column_for_table(schema, "v2_server_route", "created_at", "route_created_at"),
        updated_at =
            user_column_for_table(schema, "v2_server_route", "updated_at", "route_updated_at"),
    )
}

fn validate_route_match(value: Value) -> Result<String, &'static str> {
    let values = value.as_array().ok_or("route_match_must_be_array")?;
    let filtered = values
        .iter()
        .filter(|item| {
            !item.is_null() && !(item.as_str().is_some_and(|text| text.trim().is_empty()))
        })
        .cloned()
        .collect::<Vec<_>>();
    serde_json::to_string(&filtered).map_err(|_| "route_match_invalid")
}

async fn admin_server_route_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !admin_server_route_schema_ready(&state.schema) {
        return Json(json!({"data": []})).into_response();
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query(&format!(
        "{} ORDER BY id ASC",
        admin_server_route_projection(&state.schema)
    ))
    .fetch_all(pool)
    .await
    {
        Ok(rows) => {
            Json(json!({"data": rows.iter().map(admin_server_route_item).collect::<Vec<_>>() }))
                .into_response()
        }
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "route_query_failed"),
    }
}

async fn admin_server_route_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminRouteSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !admin_server_route_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "route_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut assignments = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    if let Some(remarks) = payload.remarks.clone() {
        let value = match validate_text(&remarks, "remarks", 255) {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) => return xboard_failure(StatusCode::BAD_REQUEST, "route_remarks_required"),
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        };
        assignments.push("`remarks` = ?".to_owned());
        binds.push(value);
    }
    if let Some(match_value) = payload.match_value.clone() {
        let value = match validate_route_match(match_value) {
            Ok(value) => value,
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        };
        assignments.push("`match` = ?".to_owned());
        binds.push(value);
    }
    if let Some(action) = payload.action.clone() {
        let value = action.trim().to_ascii_lowercase();
        if !["block", "direct", "dns", "proxy"].contains(&value.as_str()) {
            return xboard_failure(StatusCode::BAD_REQUEST, "route_action_invalid");
        };
        assignments.push("`action` = ?".to_owned());
        binds.push(value);
    }
    if let Some(action_value) = payload.action_value.clone() {
        let value = if let Some(value) = action_value.as_str() {
            value.to_owned()
        } else {
            serde_json::to_string(&action_value).unwrap_or_default()
        };
        if state.schema.has_column("v2_server_route", "action_value") {
            assignments.push("`action_value` = ?".to_owned());
            binds.push(value);
        }
    }
    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_route_update");
        }
        if state.schema.has_column("v2_server_route", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let sql = format!(
            "UPDATE `v2_server_route` SET {} WHERE id = ?",
            assignments.join(", ")
        );
        let mut query = sqlx::query(&sql);
        for value in binds {
            query = query.bind(value);
        }
        let result = match query.bind(id).execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "route_update_failed");
            }
        };
        if result.rows_affected() != 1 {
            return xboard_failure(StatusCode::NOT_FOUND, "route_not_found");
        }
        record_audit(
            &state,
            &actor,
            "route.update",
            "v2_server_route",
            Some(id),
            "success",
        )
        .await;
        return xboard_success(json!(true));
    }
    if assignments.len() < 3 {
        return xboard_failure(
            StatusCode::BAD_REQUEST,
            "route_remarks_match_action_required",
        );
    }
    let mut columns = vec!["remarks", "match", "action"];
    let mut values = vec!["?", "?", "?"];
    let mut create_binds = binds;
    if state.schema.has_column("v2_server_route", "action_value") && payload.action_value.is_some()
    {
        columns.push("action_value");
        values.push("?");
    }
    if state.schema.has_column("v2_server_route", "created_at") {
        columns.push("created_at");
        values.push(epoch_or_now(&state.schema, "v2_server_route", "created_at"));
    }
    if state.schema.has_column("v2_server_route", "updated_at") {
        columns.push("updated_at");
        values.push(epoch_or_now(&state.schema, "v2_server_route", "updated_at"));
    }
    let columns = columns
        .iter()
        .map(|column| format!("`{column}`"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO `v2_server_route` ({columns}) VALUES ({})",
        values.join(",")
    );
    let mut query = sqlx::query(&sql);
    for value in create_binds.drain(..) {
        query = query.bind(value);
    }
    match query.execute(pool).await {
        Ok(result) => {
            let id = result.last_insert_id() as i64;
            record_audit(
                &state,
                &actor,
                "route.create",
                "v2_server_route",
                Some(id),
                "success",
            )
            .await;
            xboard_success(json!({"id":id}))
        }
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "route_create_failed"),
    }
}

async fn admin_server_route_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    };
    if !admin_server_route_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "route_schema_incompatible");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("DELETE FROM `v2_server_route` WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "route.delete",
                "v2_server_route",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "route_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "route_delete_failed"),
    }
}

type ServerManageField = (&'static str, Option<String>);

fn server_manage_object(payload: &Value) -> Result<&serde_json::Map<String, Value>, String> {
    payload
        .as_object()
        .ok_or_else(|| "request_body_must_be_object".to_owned())
}

fn server_manage_i64(value: &Value, field: &str) -> Result<Option<i64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let parsed = match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|item| i64::try_from(item).ok())),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    parsed
        .ok_or_else(|| format!("{field}_must_be_integer"))
        .map(Some)
}

fn server_manage_f64(value: &Value, field: &str) -> Result<Option<f64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let parsed = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let parsed = parsed.ok_or_else(|| format!("{field}_must_be_number"))?;
    if !parsed.is_finite() {
        return Err(format!("{field}_must_be_finite"));
    }
    Ok(Some(parsed))
}

fn server_manage_bool(value: &Value, field: &str) -> Result<Option<bool>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let parsed = match value {
        Value::Bool(value) => Some(*value),
        Value::Number(number) => number.as_i64().map(|value| value != 0),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    };
    parsed
        .ok_or_else(|| format!("{field}_must_be_boolean"))
        .map(Some)
}

fn server_manage_text(
    value: &Value,
    field: &str,
    max_len: usize,
) -> Result<Option<String>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("{field}_must_be_string"))?;
    validate_text(text, field, max_len).map(Some)
}

fn server_manage_push(
    fields: &mut Vec<ServerManageField>,
    schema: &SchemaSnapshot,
    column: &'static str,
    value: Option<String>,
) {
    if schema.has_column("v2_server", column) && !fields.iter().any(|(name, _)| *name == column) {
        fields.push((column, value));
    }
}

fn collect_server_manage_fields(
    schema: &SchemaSnapshot,
    object: &serde_json::Map<String, Value>,
) -> Result<Vec<ServerManageField>, String> {
    let mut fields = Vec::new();
    for (column, key, max_len) in [
        ("type", "type", 64usize),
        ("code", "code", 255usize),
        ("name", "name", 255usize),
        ("host", "host", 255usize),
    ] {
        if let Some(value) = object.get(key) {
            let text = server_manage_text(value, key, max_len)?;
            let text = if column == "type" {
                text.map(|text| validate_node_type(&text)).transpose()?
            } else {
                text
            };
            server_manage_push(&mut fields, schema, column, text);
        }
    }

    for (column, key) in [
        ("parent_id", "parent_id"),
        ("machine_id", "machine_id"),
        ("port", "port"),
        ("server_port", "server_port"),
        ("transfer_enable", "transfer_enable"),
        ("rate_time_enable", "rate_time_enable"),
        ("show", "show"),
        ("sort", "sort"),
        ("u", "u"),
        ("d", "d"),
    ] {
        if let Some(value) = object.get(key) {
            let parsed = server_manage_i64(value, key)?;
            if let Some(number) = parsed {
                if matches!(column, "port" | "server_port") {
                    validate_port(number, key)?;
                }
                if matches!(column, "show" | "rate_time_enable") && !matches!(number, 0 | 1) {
                    return Err(format!("{key}_must_be_zero_or_one"));
                }
                if matches!(column, "u" | "d" | "transfer_enable") && number < 0 {
                    return Err(format!("{key}_must_be_non_negative"));
                }
            }
            server_manage_push(
                &mut fields,
                schema,
                column,
                parsed.map(|number| number.to_string()),
            );
        }
    }

    if let Some(value) = object.get("rate") {
        let parsed = server_manage_f64(value, "rate")?;
        if parsed.is_some_and(|number| number < 0.0) {
            return Err("rate_must_be_non_negative".to_owned());
        }
        server_manage_push(
            &mut fields,
            schema,
            "rate",
            parsed.map(|number| number.to_string()),
        );
    }
    if let Some(value) = object.get("enabled") {
        let parsed = server_manage_bool(value, "enabled")?;
        server_manage_push(
            &mut fields,
            schema,
            "enabled",
            parsed.map(|value| if value { "1" } else { "0" }.to_owned()),
        );
    }

    for (column, key) in [
        ("group_ids", "group_ids"),
        ("route_ids", "route_ids"),
        ("tags", "tags"),
        ("rate_time_ranges", "rate_time_ranges"),
        ("custom_outbounds", "custom_outbounds"),
        ("custom_routes", "custom_routes"),
    ] {
        if let Some(value) = object.get(key) {
            let serialized = if value.is_null() {
                None
            } else if column == "group_ids" {
                Some(validate_group_ids(value.clone())?)
            } else {
                Some(validate_json_array(value.clone(), key)?)
            };
            server_manage_push(&mut fields, schema, column, serialized);
        }
    }
    if let Some(value) = object.get("protocol_settings") {
        if !value.is_null() {
            validate_config_patch(value, "protocol_settings")?;
        }
        server_manage_push(
            &mut fields,
            schema,
            "protocol_settings",
            (!value.is_null())
                .then(|| serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())),
        );
    }
    if let Some(value) = object.get("cert_config") {
        if !value.is_null() {
            validate_config_patch(value, "cert_config")?;
        }
        server_manage_push(
            &mut fields,
            schema,
            "cert_config",
            (!value.is_null())
                .then(|| serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())),
        );
    }
    Ok(fields)
}

fn add_server_manage_default(
    fields: &mut Vec<ServerManageField>,
    schema: &SchemaSnapshot,
    column: &'static str,
    value: &str,
) {
    server_manage_push(fields, schema, column, Some(value.to_owned()));
}

fn server_manage_ids(
    object: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Vec<i64>, String> {
    let values = object
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{field}_must_be_array"))?;
    if values.is_empty() || values.len() > 500 {
        return Err(format!("{field}_must_contain_1_to_500_items"));
    }
    let mut ids = Vec::with_capacity(values.len());
    for value in values {
        let id = server_manage_i64(value, field)?
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("{field}_must_contain_positive_integers"))?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn server_manage_placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}

async fn admin_server_manage_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !state.schema.has_table("v2_server") || !state.schema.has_column("v2_server", "id") {
        return xboard_failure(StatusCode::CONFLICT, "server_schema_incompatible");
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let id = match object.get("id") {
        Some(value) => match server_manage_i64(value, "id") {
            Ok(id) => id,
            Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
        },
        None => None,
    };
    let mut fields = match collect_server_manage_fields(&state.schema, object) {
        Ok(fields) => fields,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if let Some(id) = id {
        if id <= 0 {
            return xboard_failure(StatusCode::BAD_REQUEST, "id_must_be_positive");
        }
        if fields.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_server_update");
        }
        let mut assignments = fields
            .iter()
            .map(|(column, _)| format!("`{column}` = ?"))
            .collect::<Vec<_>>();
        if state.schema.has_column("v2_server", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let update_sql = format!(
            "UPDATE `v2_server` SET {} WHERE id = ?",
            assignments.join(", ")
        );
        let mut query = sqlx::query(&update_sql);
        for (_, value) in fields.drain(..) {
            query = query.bind(value);
        }
        let result = match query.bind(id).execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "server_update_failed");
            }
        };
        if result.rows_affected() != 1 {
            return xboard_failure(StatusCode::NOT_FOUND, "server_not_found");
        }
        record_audit(
            &state,
            &actor,
            "server.update",
            "v2_server",
            Some(id),
            "success",
        )
        .await;
        let _ = state
            .admin_events
            .send(json!({"type":"node_change","node_id":id,"reason":"server_update"}).to_string());
        return xboard_success(json!(true));
    }

    for required in ["type", "name", "host", "port", "server_port", "rate"] {
        if !fields.iter().any(|(column, _)| *column == required) {
            return xboard_failure(StatusCode::BAD_REQUEST, format!("{required}_required"));
        }
    }
    for (column, value) in [
        ("group_ids", "[]"),
        ("route_ids", "[]"),
        ("tags", "[]"),
        ("rate_time_ranges", "[]"),
        ("custom_outbounds", "[]"),
        ("custom_routes", "[]"),
        ("protocol_settings", "{}"),
        ("rate", "1"),
        ("transfer_enable", "0"),
        ("u", "0"),
        ("d", "0"),
        ("rate_time_enable", "0"),
        ("show", "0"),
        ("enabled", "1"),
        ("sort", "0"),
    ] {
        add_server_manage_default(&mut fields, &state.schema, column, value);
    }
    if state.schema.has_column("v2_server", "created_at") {
        fields.push(("created_at", None));
    }
    if state.schema.has_column("v2_server", "updated_at") {
        fields.push(("updated_at", None));
    }
    let columns = fields
        .iter()
        .map(|(column, _)| format!("`{column}`"))
        .collect::<Vec<_>>()
        .join(",");
    let values = fields
        .iter()
        .map(|(column, value)| {
            if value.is_none() && (*column == "created_at" || *column == "updated_at") {
                epoch_or_now(&state.schema, "v2_server", column).to_owned()
            } else {
                "?".to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    let insert_sql = format!("INSERT INTO `v2_server` ({columns}) VALUES ({values})");
    let mut query = sqlx::query(&insert_sql);
    for (column, value) in fields {
        if value.is_none() && (column == "created_at" || column == "updated_at") {
            continue;
        }
        query = query.bind(value);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "server_create_failed");
        }
    };
    let id = result.last_insert_id() as i64;
    record_audit(
        &state,
        &actor,
        "server.create",
        "v2_server",
        Some(id),
        "success",
    )
    .await;
    let _ = state
        .admin_events
        .send(json!({"type":"node_change","node_id":id,"reason":"server_create"}).to_string());
    xboard_success(json!(true))
}

async fn admin_server_manage_update_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let mut update = serde_json::Map::new();
    for key in ["id", "show", "machine_id", "enabled"] {
        if let Some(value) = object.get(key) {
            update.insert(key.to_owned(), value.clone());
        }
    }
    admin_server_manage_save_v2_path(
        State(state),
        headers,
        Path(String::new()),
        Json(Value::Object(update)),
    )
    .await
}

async fn admin_server_manage_sort_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !state.schema.has_table("v2_server") || !state.schema.has_column("v2_server", "sort") {
        return xboard_failure(StatusCode::CONFLICT, "server_sort_schema_incompatible");
    }
    let values = payload
        .as_array()
        .or_else(|| payload.get("data").and_then(Value::as_array))
        .or_else(|| payload.get("items").and_then(Value::as_array));
    let Some(values) = values else {
        return xboard_failure(StatusCode::BAD_REQUEST, "sort_body_must_be_array");
    };
    if values.is_empty() || values.len() > 500 {
        return xboard_failure(
            StatusCode::BAD_REQUEST,
            "sort_body_must_contain_1_to_500_items",
        );
    }
    let mut updates = Vec::with_capacity(values.len());
    for value in values {
        let Some(item) = value.as_object() else {
            return xboard_failure(StatusCode::BAD_REQUEST, "sort_item_must_be_object");
        };
        let id = match item
            .get("id")
            .and_then(|value| server_manage_i64(value, "id").ok().flatten())
        {
            Some(id) if id > 0 => id,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "sort_id_invalid"),
        };
        let order = match item
            .get("order")
            .or_else(|| item.get("sort"))
            .and_then(|value| server_manage_i64(value, "order").ok().flatten())
        {
            Some(order) if (-1_000_000..=1_000_000).contains(&order) => order,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "sort_order_invalid"),
        };
        updates.push((id, order));
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "sort_transaction_failed");
        }
    };
    for (id, order) in &updates {
        let updated_clause = if state.schema.has_column("v2_server", "updated_at") {
            format!(", {UPDATED_AT_ASSIGNMENT_SQL}")
        } else {
            String::new()
        };
        let sql = format!("UPDATE `v2_server` SET `sort` = ?{updated_clause} WHERE id = ?");
        if sqlx::query(&sql)
            .bind(*order)
            .bind(*id)
            .execute(&mut *transaction)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "sort_update_failed");
        }
    }
    if transaction.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "sort_commit_failed");
    }
    record_audit(&state, &actor, "server.sort", "v2_server", None, "success").await;
    let _ = state.admin_events.send(
        json!({"type":"node_change","reason":"server_sort","affected":updates.len()}).to_string(),
    );
    xboard_success(json!(true))
}

async fn admin_server_manage_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(id) = object
        .get("id")
        .and_then(|value| server_manage_i64(value, "id").ok().flatten())
        .filter(|id| *id > 0)
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("DELETE FROM `v2_server` WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "server.delete",
                "v2_server",
                Some(id),
                "success",
            )
            .await;
            let _ = state.admin_events.send(
                json!({"type":"node_change","node_id":id,"reason":"server_delete"}).to_string(),
            );
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "server_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "server_delete_failed"),
    }
}

async fn admin_server_manage_batch_delete_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let ids = match server_manage_ids(object, "ids") {
        Ok(ids) => ids,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let sql = format!(
        "DELETE FROM `v2_server` WHERE id IN ({})",
        server_manage_placeholders(ids.len())
    );
    let mut query = sqlx::query(&sql);
    for id in &ids {
        query = query.bind(*id);
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_batch_delete_failed",
            );
        }
    };
    record_audit(
        &state,
        &actor,
        "server.batch_delete",
        "v2_server",
        None,
        "success",
    )
    .await;
    let _ = state.admin_events.send(
        json!({"type":"node_change","reason":"server_batch_delete","affected":result.rows_affected()}).to_string(),
    );
    xboard_success(json!(true))
}

async fn admin_server_manage_reset_traffic_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(id) = object
        .get("id")
        .and_then(|value| server_manage_i64(value, "id").ok().flatten())
        .filter(|id| *id > 0)
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_server", "u") || !state.schema.has_column("v2_server", "d") {
        return xboard_failure(StatusCode::CONFLICT, "server_traffic_schema_incompatible");
    }
    let updated_clause = if state.schema.has_column("v2_server", "updated_at") {
        format!(", {UPDATED_AT_ASSIGNMENT_SQL}")
    } else {
        String::new()
    };
    match sqlx::query(&format!(
        "UPDATE `v2_server` SET `u` = 0, `d` = 0{updated_clause} WHERE id = ?"
    ))
    .bind(id)
    .execute(pool)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "server.reset_traffic",
                "v2_server",
                Some(id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "server_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_traffic_reset_failed",
        ),
    }
}

async fn admin_server_manage_batch_reset_traffic_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let ids = match server_manage_ids(object, "ids") {
        Ok(ids) => ids,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_column("v2_server", "u") || !state.schema.has_column("v2_server", "d") {
        return xboard_failure(StatusCode::CONFLICT, "server_traffic_schema_incompatible");
    }
    let updated_clause = if state.schema.has_column("v2_server", "updated_at") {
        format!(", {UPDATED_AT_ASSIGNMENT_SQL}")
    } else {
        String::new()
    };
    let sql = format!(
        "UPDATE `v2_server` SET `u` = 0, `d` = 0{updated_clause} WHERE id IN ({})",
        server_manage_placeholders(ids.len())
    );
    let mut query = sqlx::query(&sql);
    for id in &ids {
        query = query.bind(*id);
    }
    if query.execute(pool).await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_traffic_batch_reset_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "server.batch_reset_traffic",
        "v2_server",
        None,
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_server_manage_batch_update_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let ids = match server_manage_ids(object, "ids") {
        Ok(ids) => ids,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let mut fields = match collect_server_manage_fields(&state.schema, object) {
        Ok(fields) => fields
            .into_iter()
            .filter(|(column, _)| matches!(*column, "show" | "enabled" | "machine_id"))
            .collect::<Vec<_>>(),
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    if fields.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "no_batch_update_fields");
    }
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut assignments = fields
        .iter()
        .map(|(column, _)| format!("`{column}` = ?"))
        .collect::<Vec<_>>();
    if state.schema.has_column("v2_server", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let sql = format!(
        "UPDATE `v2_server` SET {} WHERE id IN ({})",
        assignments.join(", "),
        server_manage_placeholders(ids.len())
    );
    let mut query = sqlx::query(&sql);
    for (_, value) in fields.drain(..) {
        query = query.bind(value);
    }
    for id in &ids {
        query = query.bind(*id);
    }
    if query.execute(pool).await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_batch_update_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "server.batch_update",
        "v2_server",
        None,
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_server_manage_copy_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let object = match server_manage_object(&payload) {
        Ok(object) => object,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let Some(id) = object
        .get("id")
        .and_then(|value| server_manage_i64(value, "id").ok().flatten())
        .filter(|id| *id > 0)
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let copy_columns = [
        "type",
        "code",
        "parent_id",
        "machine_id",
        "name",
        "host",
        "port",
        "server_port",
        "rate",
        "transfer_enable",
        "u",
        "d",
        "rate_time_enable",
        "rate_time_ranges",
        "tags",
        "group_ids",
        "route_ids",
        "protocol_settings",
        "custom_outbounds",
        "custom_routes",
        "cert_config",
        "show",
        "enabled",
        "sort",
        "created_at",
        "updated_at",
    ];
    let columns = copy_columns
        .iter()
        .filter(|column| state.schema.has_column("v2_server", column))
        .copied()
        .collect::<Vec<_>>();
    if columns.is_empty() {
        return xboard_failure(StatusCode::CONFLICT, "server_copy_schema_incompatible");
    }
    let expressions = columns
        .iter()
        .map(|column| match *column {
            "code" => "NULL".to_owned(),
            "show" | "u" | "d" => "0".to_owned(),
            "created_at" | "updated_at" => {
                epoch_or_now(&state.schema, "v2_server", column).to_owned()
            }
            _ => format!("`{column}`"),
        })
        .collect::<Vec<_>>();
    let sql = format!(
        "INSERT INTO `v2_server` ({}) SELECT {} FROM `v2_server` WHERE id = ?",
        columns
            .iter()
            .map(|column| format!("`{column}`"))
            .collect::<Vec<_>>()
            .join(","),
        expressions.join(",")
    );
    match sqlx::query(&sql).bind(id).execute(pool).await {
        Ok(result) if result.rows_affected() == 1 => {
            let new_id = result.last_insert_id() as i64;
            record_audit(
                &state,
                &actor,
                "server.copy",
                "v2_server",
                Some(new_id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "server_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "server_copy_failed"),
    }
}

fn ech_pem(label: &str, bytes: &[u8]) -> String {
    let encoded = base64_encode(bytes, false, true);
    let mut output = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        output.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        output.push('\n');
    }
    output.push_str(&format!("-----END {label}-----"));
    output
}

async fn admin_server_manage_generate_ech_key_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminEchQuery>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let public_name = query
        .public_name
        .unwrap_or_else(|| "ech.example.com".to_owned());
    if public_name.len() > 253
        || public_name.is_empty()
        || !public_name.is_ascii()
        || public_name
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "public_name_invalid");
    }
    let mut seed = [0_u8; 32];
    if getrandom::fill(&mut seed).is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "key_entropy_unavailable");
    }
    let secret = X25519StaticSecret::from(seed);
    let public = X25519PublicKey::from(&secret);
    let config_id = Uuid::new_v4().as_bytes()[0];
    let mut contents = Vec::with_capacity(320);
    contents.push(config_id);
    contents.extend_from_slice(&0x0020_u16.to_be_bytes());
    contents.extend_from_slice(&32_u16.to_be_bytes());
    contents.extend_from_slice(public.as_bytes());
    contents.extend_from_slice(&8_u16.to_be_bytes());
    contents.extend_from_slice(&0x0001_u16.to_be_bytes());
    contents.extend_from_slice(&0x0001_u16.to_be_bytes());
    contents.extend_from_slice(&0x0001_u16.to_be_bytes());
    contents.extend_from_slice(&0x0003_u16.to_be_bytes());
    contents.push(0);
    contents.push(public_name.len() as u8);
    contents.extend_from_slice(public_name.as_bytes());
    contents.extend_from_slice(&0_u16.to_be_bytes());
    let mut ech_config = Vec::with_capacity(contents.len() + 4);
    ech_config.extend_from_slice(&0xfe0d_u16.to_be_bytes());
    ech_config.extend_from_slice(&(contents.len() as u16).to_be_bytes());
    ech_config.extend_from_slice(&contents);
    let mut config_list = Vec::with_capacity(ech_config.len() + 2);
    config_list.extend_from_slice(&(ech_config.len() as u16).to_be_bytes());
    config_list.extend_from_slice(&ech_config);
    let mut keys_payload = Vec::with_capacity(seed.len() + ech_config.len() + 4);
    keys_payload.extend_from_slice(&32_u16.to_be_bytes());
    keys_payload.extend_from_slice(&seed);
    keys_payload.extend_from_slice(&(ech_config.len() as u16).to_be_bytes());
    keys_payload.extend_from_slice(&ech_config);
    record_audit(
        &state,
        &actor,
        "server.generate_ech_key",
        "v2_server",
        None,
        "success",
    )
    .await;
    xboard_success(json!({
        "key": ech_pem("ECH KEYS", &keys_payload),
        "config": ech_pem("ECH CONFIGS", &config_list)
    }))
}

fn redact_admin_setting(key: &str, value: Value) -> Value {
    let lower = key.to_ascii_lowercase();
    if [
        "password", "secret", "token", "private", "api_key", "webhook",
    ]
    .iter()
    .any(|part| lower.contains(part))
    {
        Value::String("***".to_owned())
    } else {
        value
    }
}

async fn admin_config_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_settings") {
        return xboard_failure(StatusCode::CONFLICT, "settings_schema_incompatible");
    }
    let settings = database_settings(pool, &state.schema).await;
    let redacted = settings
        .into_iter()
        .map(|(key, value)| (key.clone(), redact_admin_setting(&key, value)))
        .collect::<serde_json::Map<_, _>>();
    xboard_success(json!({
        "settings": Value::Object(redacted),
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state)
    }))
}

async fn admin_config_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_settings")
        || !state.schema.has_column("v2_settings", "name")
        || !state.schema.has_column("v2_settings", "value")
    {
        return xboard_failure(StatusCode::CONFLICT, "settings_schema_incompatible");
    }
    let object = payload
        .get("settings")
        .and_then(Value::as_object)
        .or_else(|| payload.as_object());
    let Some(object) = object else {
        return xboard_failure(StatusCode::BAD_REQUEST, "settings_object_required");
    };
    if object.len() > 200 {
        return xboard_failure(StatusCode::BAD_REQUEST, "settings_batch_too_large");
    }
    let has_updated_at = state.schema.has_column("v2_settings", "updated_at");
    let has_created_at = state.schema.has_column("v2_settings", "created_at");
    let mut columns = vec!["name", "value"];
    let mut values = vec!["?", "?"];
    if has_created_at {
        columns.push("created_at");
        values.push("CURRENT_TIMESTAMP");
    }
    if has_updated_at {
        columns.push("updated_at");
        values.push("CURRENT_TIMESTAMP");
    }
    let update_clause = if has_updated_at {
        "value = ?, updated_at = CURRENT_TIMESTAMP"
    } else {
        "value = ?"
    };
    let sql = format!(
        "INSERT INTO v2_settings ({}) VALUES ({}) ON DUPLICATE KEY UPDATE {}",
        columns.join(", "),
        values.join(", "),
        update_clause
    );
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "settings_begin_failed");
        }
    };
    for (key, value) in object {
        let key = key.trim();
        if key.is_empty() || key.len() > 255 || key.chars().any(char::is_control) {
            return xboard_failure(StatusCode::BAD_REQUEST, "settings_key_invalid");
        }
        let serialized = match serde_json::to_string(value) {
            Ok(value) if value.len() <= 512 * 1024 => value,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "settings_value_invalid"),
        };
        let mut statement = sqlx::query(&sql).bind(key).bind(&serialized);
        if has_updated_at {
            statement = statement.bind(&serialized);
        }
        if statement.execute(&mut *tx).await.is_err() {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "settings_save_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "settings_commit_failed");
    }
    record_audit(
        &state,
        &actor,
        "config.save",
        "v2_settings",
        None,
        "success",
    )
    .await;
    xboard_success(json!({"saved": object.len()}))
}

async fn admin_config_test_send_mail_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "mail_not_configured")
}

async fn admin_config_email_template_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    // XBoard exposes this endpoint as a discovery call for the template
    // directories.  7Board keeps the editable templates in the database and
    // ships one deterministic built-in mail theme, so returning the logical
    // name preserves the old response contract without probing a writable
    // filesystem or claiming that mail delivery is configured.
    xboard_success(json!(["default"]))
}

async fn admin_config_theme_template_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    // The canary serves the bundled 7Board administrative shell.  Advertise
    // that built-in theme for old panels that only need to populate a
    // selector; uploaded/dynamic theme packages remain guarded by the theme
    // runtime endpoint.
    xboard_success(json!(["Xboard"]))
}

async fn admin_config_telegram_webhook_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(
        StatusCode::NOT_IMPLEMENTED,
        "telegram_webhook_not_configured",
    )
}

async fn admin_stat_override_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let users = count_table(pool, &state.schema, "v2_user")
        .await
        .unwrap_or_default();
    let nodes = count_table(pool, &state.schema, "v2_server")
        .await
        .unwrap_or_default();
    let orders = count_table(pool, &state.schema, "v2_order")
        .await
        .unwrap_or_default();
    xboard_success(json!({
        "users": users,
        "nodes": nodes,
        "orders": orders,
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state)
    }))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn parse_admin_stat_date(value: &str, end_of_day: bool) -> Option<i64> {
    let mut pieces = value.trim().split('-');
    let year = pieces.next()?.parse::<i64>().ok()?;
    let month = pieces.next()?.parse::<i64>().ok()?;
    let day = pieces.next()?.parse::<i64>().ok()?;
    if pieces.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
    {
        return None;
    }
    let timestamp = days_from_civil(year, month, day).checked_mul(86_400)?;
    timestamp.checked_add(if end_of_day { 86_399 } else { 0 })
}

fn admin_stat_bounds(query: &AdminStatQuery) -> (Option<i64>, Option<i64>) {
    let start = query.start.or_else(|| {
        query
            .start_date
            .as_deref()
            .and_then(|value| parse_admin_stat_date(value, false))
    });
    let end = query.end.or_else(|| {
        query
            .end_date
            .as_deref()
            .and_then(|value| parse_admin_stat_date(value, true))
    });
    (start, end)
}

fn admin_stat_limit(query: &AdminStatQuery) -> i64 {
    query.limit.or(query.page_size).unwrap_or(20).clamp(1, 500) as i64
}

fn admin_stat_offset(query: &AdminStatQuery) -> i64 {
    query
        .current
        .unwrap_or(1)
        .saturating_sub(1)
        .saturating_mul(admin_stat_limit(query) as u64)
        .min(i64::MAX as u64) as i64
}

fn stat_source_table(schema: &SchemaSnapshot) -> Option<&'static str> {
    ["v2_stat_server", "v2_server_stat"]
        .into_iter()
        .find(|table| {
            schema.has_table(table)
                && schema.has_column(table, "record_at")
                && schema.has_column(table, "u")
                && schema.has_column(table, "d")
        })
}

fn zero_traffic_value() -> Value {
    json!({
        "upload": 0,
        "download": 0,
        "total": 0
    })
}

async fn aggregate_traffic(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    table: &str,
    start: Option<i64>,
    end: Option<i64>,
) -> Value {
    if !schema.has_table(table) || !schema.has_column(table, "u") || !schema.has_column(table, "d")
    {
        return zero_traffic_value();
    }
    let mut sql = format!(
        "SELECT COALESCE(SUM(u), 0) AS upload, COALESCE(SUM(d), 0) AS download, \
         COALESCE(SUM(u + d), 0) AS total FROM {table}"
    );
    let mut conditions = Vec::new();
    if start.is_some() && schema.has_column(table, "record_at") {
        conditions.push("record_at >= ?");
    }
    if end.is_some() && schema.has_column(table, "record_at") {
        conditions.push("record_at < ?");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    let mut statement = sqlx::query(&sql);
    if let Some(start) = start.filter(|_| schema.has_column(table, "record_at")) {
        statement = statement.bind(start);
    }
    if let Some(end) = end.filter(|_| schema.has_column(table, "record_at")) {
        statement = statement.bind(end);
    }
    let Ok(row) = statement.fetch_one(pool).await else {
        return zero_traffic_value();
    };
    json!({
        "upload": row_i64(&row, "upload").unwrap_or_default().max(0),
        "download": row_i64(&row, "download").unwrap_or_default().max(0),
        "total": row_i64(&row, "total").unwrap_or_default().max(0)
    })
}

async fn aggregate_order_stat(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    start: Option<i64>,
    end: Option<i64>,
) -> Value {
    let table = "v2_stat";
    if !schema.has_table(table) || !schema.has_column(table, "record_at") {
        return json!({
            "paid_total": 0,
            "paid_count": 0,
            "commission_total": 0,
            "commission_count": 0
        });
    }
    let columns = [
        ("paid_total", "paid_total"),
        ("paid_count", "paid_count"),
        ("commission_total", "commission_total"),
        ("commission_count", "commission_count"),
    ];
    let projection = columns
        .iter()
        .map(|(column, alias)| {
            if schema.has_column(table, column) {
                format!("COALESCE(SUM({column}), 0) AS {alias}")
            } else {
                format!("0 AS {alias}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!("SELECT {projection} FROM {table}");
    let mut conditions = Vec::new();
    if start.is_some() {
        conditions.push("record_at >= ?");
    }
    if end.is_some() {
        conditions.push("record_at < ?");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    let mut statement = sqlx::query(&sql);
    if let Some(start) = start {
        statement = statement.bind(start);
    }
    if let Some(end) = end {
        statement = statement.bind(end);
    }
    let Ok(row) = statement.fetch_one(pool).await else {
        return json!({
            "paid_total": 0,
            "paid_count": 0,
            "commission_total": 0,
            "commission_count": 0
        });
    };
    json!({
        "paid_total": row_i64(&row, "paid_total").unwrap_or_default(),
        "paid_count": row_i64(&row, "paid_count").unwrap_or_default(),
        "commission_total": row_i64(&row, "commission_total").unwrap_or_default(),
        "commission_count": row_i64(&row, "commission_count").unwrap_or_default()
    })
}

async fn admin_stat_stats_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(_query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let now = now_unix() as i64;
    let today_start = now - now.rem_euclid(86_400);
    let (year, month, _) = civil_from_days(today_start / 86_400);
    let month_start = days_from_civil(year, month, 1) * 86_400;
    let nodes = count_table(pool, &state.schema, "v2_server")
        .await
        .unwrap_or_default();
    let users = count_table(pool, &state.schema, "v2_user")
        .await
        .unwrap_or_default();
    let orders = count_table(pool, &state.schema, "v2_order")
        .await
        .unwrap_or_default();
    let online_nodes = if state.schema.has_table("v2_server")
        && state.schema.has_column("v2_server", "is_online")
    {
        sqlx::query("SELECT COUNT(*) AS count FROM v2_server WHERE is_online <> 0")
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
    } else {
        0
    };
    let (online_users, online_devices) = if state.schema.has_table("v2_user")
        && state.schema.has_column("v2_user", "t")
        && state.schema.has_column("v2_user", "online_count")
    {
        sqlx::query(
            "SELECT COUNT(*) AS users, CAST(COALESCE(SUM(online_count), 0) AS SIGNED) AS devices \
             FROM v2_user WHERE t >= ?",
        )
        .bind(now.saturating_sub(600))
        .fetch_one(pool)
        .await
        .ok()
        .map(|row| {
            (
                row_i64(&row, "users").unwrap_or_default(),
                row_i64(&row, "devices").unwrap_or_default(),
            )
        })
        .unwrap_or_default()
    } else {
        (0, 0)
    };
    let traffic_table = stat_source_table(&state.schema);
    let today_traffic = match traffic_table {
        Some(table) => {
            aggregate_traffic(pool, &state.schema, table, Some(today_start), Some(now)).await
        }
        None => zero_traffic_value(),
    };
    let month_traffic = match traffic_table {
        Some(table) => {
            aggregate_traffic(pool, &state.schema, table, Some(month_start), Some(now)).await
        }
        None => zero_traffic_value(),
    };
    let total_traffic = match traffic_table {
        Some(table) => aggregate_traffic(pool, &state.schema, table, None, None).await,
        None => zero_traffic_value(),
    };
    let today_order = aggregate_order_stat(pool, &state.schema, Some(today_start), Some(now)).await;
    let month_order = aggregate_order_stat(pool, &state.schema, Some(month_start), Some(now)).await;
    let total_order = aggregate_order_stat(pool, &state.schema, None, None).await;
    let current_month_new_users =
        if state.schema.has_table("v2_user") && state.schema.has_column("v2_user", "created_at") {
            sqlx::query(
                "SELECT COUNT(*) AS count FROM v2_user WHERE created_at >= ? AND created_at < ?",
            )
            .bind(month_start)
            .bind(now)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
        } else {
            0
        };
    let active_users =
        if state.schema.has_table("v2_user") && state.schema.has_column("v2_user", "expired_at") {
            sqlx::query(
                "SELECT COUNT(*) AS count FROM v2_user \
             WHERE expired_at IS NULL OR expired_at = 0 OR expired_at >= ?",
            )
            .bind(now)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default()
        } else {
            users
        };
    let ticket_pending_total =
        if state.schema.has_table("v2_ticket") && state.schema.has_column("v2_ticket", "status") {
            sqlx::query("SELECT COUNT(*) AS count FROM v2_ticket WHERE status = 0")
                .fetch_one(pool)
                .await
                .ok()
                .and_then(|row| row_i64(&row, "count"))
                .unwrap_or_default()
        } else {
            0
        };
    let runtime_members = state.runtime.read().await.runtime_member_count(now_unix());
    let current_month_income = month_order
        .get("paid_total")
        .cloned()
        .unwrap_or_else(|| json!(0));
    let today_income = today_order
        .get("paid_total")
        .cloned()
        .unwrap_or_else(|| json!(0));
    xboard_success(json!({
        "todayIncome": today_income,
        "dayIncomeGrowth": 0,
        "currentMonthIncome": current_month_income,
        "lastMonthIncome": 0,
        "monthIncomeGrowth": 0,
        "lastMonthIncomeGrowth": 0,
        "currentMonthCommissionPayout": month_order.get("commission_total").cloned().unwrap_or_else(|| json!(0)),
        "lastMonthCommissionPayout": 0,
        "commissionGrowth": 0,
        "commissionPendingTotal": 0,
        "currentMonthNewUsers": current_month_new_users,
        "totalUsers": users,
        "activeUsers": active_users,
        "userGrowth": 0,
        "onlineUsers": online_users,
        "onlineDevices": online_devices,
        "ticketPendingTotal": ticket_pending_total,
        "onlineNodes": online_nodes,
        "runtimeMembers": runtime_members,
        "todayTraffic": today_traffic,
        "monthTraffic": month_traffic,
        "totalTraffic": total_traffic,
        "orderTotals": total_order,
        "nodes": nodes,
        "orders": orders,
        "database_site": state.db_site.as_ref(),
        "read_only": read_only(&state)
    }))
}

async fn admin_stat_order_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_stat") || !schema.has_column("v2_stat", "record_at") {
        return xboard_success(json!({
            "code": 0,
            "message": "success",
            "data": {
                "list": [],
                "summary": {
                    "paid_total": 0,
                    "paid_count": 0,
                    "commission_total": 0,
                    "commission_count": 0
                }
            }
        }));
    }
    let (start, end) = admin_stat_bounds(&query);
    let mut projection = vec![
        "record_at".to_owned(),
        "DATE_FORMAT(FROM_UNIXTIME(record_at), '%Y-%m-%d') AS date".to_owned(),
    ];
    for column in [
        "paid_total",
        "paid_count",
        "commission_total",
        "commission_count",
    ] {
        if schema.has_column("v2_stat", column) {
            projection.push(format!("COALESCE({column}, 0) AS {column}"));
        } else {
            projection.push(format!("0 AS {column}"));
        }
    }
    let mut sql = format!("SELECT {} FROM v2_stat", projection.join(", "));
    let mut conditions = Vec::new();
    if schema.has_column("v2_stat", "record_type") {
        conditions.push("record_type = 'd'");
    }
    if start.is_some() {
        conditions.push("record_at >= ?");
    }
    if end.is_some() {
        conditions.push("record_at <= ?");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY record_at DESC LIMIT 500");
    let mut statement = sqlx::query(&sql);
    if let Some(start) = start {
        statement = statement.bind(start);
    }
    if let Some(end) = end {
        statement = statement.bind(end);
    }
    let rows = match statement.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "stat_order_query_failed");
        }
    };
    let mut list = rows
        .iter()
        .map(|row| {
            let date = row_string(row, "date").unwrap_or_default();
            let paid_total = row_i64(row, "paid_total").unwrap_or_default();
            let paid_count = row_i64(row, "paid_count").unwrap_or_default();
            let commission_total = row_i64(row, "commission_total").unwrap_or_default();
            let commission_count = row_i64(row, "commission_count").unwrap_or_default();
            if let Some(kind) = query.record_type.as_deref().filter(|value| {
                matches!(
                    *value,
                    "paid_total" | "paid_count" | "commission_total" | "commission_count"
                )
            }) {
                let value = match kind {
                    "paid_total" => paid_total,
                    "paid_count" => paid_count,
                    "commission_total" => commission_total,
                    _ => commission_count,
                };
                json!({"date": date, "value": value, "type": kind})
            } else {
                json!({
                    "date": date,
                    "paid_total": paid_total,
                    "paid_count": paid_count,
                    "commission_total": commission_total,
                    "commission_count": commission_count,
                    "avg_order_amount": if paid_count > 0 { paid_total as f64 / paid_count as f64 } else { 0.0 },
                    "avg_commission_amount": if commission_count > 0 { commission_total as f64 / commission_count as f64 } else { 0.0 }
                })
            }
        })
        .collect::<Vec<_>>();
    list.reverse();
    let summary = list.iter().fold(
        json!({
            "paid_total": 0_i64,
            "paid_count": 0_i64,
            "commission_total": 0_i64,
            "commission_count": 0_i64,
            "avg_paid_amount": 0.0_f64,
            "avg_commission_amount": 0.0_f64,
            "commission_rate": 0.0_f64
        }),
        |mut summary, item| {
            if let Some(object) = item.as_object() {
                for key in [
                    "paid_total",
                    "paid_count",
                    "commission_total",
                    "commission_count",
                ] {
                    if let Some(value) = object.get(key).and_then(Value::as_i64) {
                        let current = summary[key].as_i64().unwrap_or_default();
                        summary[key] = json!(current + value);
                    }
                }
            }
            summary
        },
    );
    let paid_total = summary["paid_total"].as_i64().unwrap_or_default();
    let paid_count = summary["paid_count"].as_i64().unwrap_or_default();
    let commission_total = summary["commission_total"].as_i64().unwrap_or_default();
    let commission_count = summary["commission_count"].as_i64().unwrap_or_default();
    let summary = json!({
        "paid_total": paid_total,
        "paid_count": paid_count,
        "commission_total": commission_total,
        "commission_count": commission_count,
        "avg_paid_amount": if paid_count > 0 { paid_total as f64 / paid_count as f64 } else { 0.0 },
        "avg_commission_amount": if commission_count > 0 { commission_total as f64 / commission_count as f64 } else { 0.0 },
        "commission_rate": if paid_total > 0 { commission_total as f64 * 100.0 / paid_total as f64 } else { 0.0 },
        "start_date": list.first().and_then(|item| item.get("date")).cloned().unwrap_or(Value::Null),
        "end_date": list.last().and_then(|item| item.get("date")).cloned().unwrap_or(Value::Null)
    });
    xboard_success(json!({
        "code": 0,
        "message": "success",
        "data": {"list": list, "summary": summary}
    }))
}

async fn admin_stat_ranking_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_user") || !schema.has_column("v2_user", "id") {
        return xboard_success(json!([]));
    }
    let upload = if schema.has_column("v2_user", "u") {
        "COALESCE(u, 0)"
    } else {
        "0"
    };
    let download = if schema.has_column("v2_user", "d") {
        "COALESCE(d, 0)"
    } else {
        "0"
    };
    let email = if schema.has_column("v2_user", "email") {
        "CAST(email AS CHAR)"
    } else {
        "''"
    };
    let limit = admin_stat_limit(&query);
    let mut sql = format!(
        "SELECT id, {email} AS email, {upload} AS upload, {download} AS download, \
         ({upload} + {download}) AS total FROM v2_user \
         ORDER BY total DESC, id ASC LIMIT ?"
    );
    let mut statement = sqlx::query(&sql);
    if let Some(user_id) = query.user_id {
        sql = sql.replace(" ORDER BY", " WHERE id = ? ORDER BY");
        statement = sqlx::query(&sql).bind(user_id);
    }
    let rows = match statement.bind(limit).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "stat_ranking_query_failed",
            );
        }
    };
    xboard_success(json!(
        rows.iter()
            .map(|row| {
                json!({
                    "id": row_i64(row, "id").unwrap_or_default(),
                    "email": row_string(row, "email").unwrap_or_default(),
                    "upload": row_i64(row, "upload").unwrap_or_default().max(0),
                    "download": row_i64(row, "download").unwrap_or_default().max(0),
                    "total": row_i64(row, "total").unwrap_or_default().max(0)
                })
            })
            .collect::<Vec<_>>()
    ))
}

async fn admin_stat_server_rank_inner(
    state: AppState,
    headers: HeaderMap,
    query: AdminStatQuery,
    yesterday: bool,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    let Some(table) = stat_source_table(schema) else {
        return xboard_success(json!([]));
    };
    if !schema.has_column(table, "server_id") {
        return xboard_success(json!([]));
    }
    let now = now_unix() as i64;
    let today_start = now - now.rem_euclid(86_400);
    let default_start = if yesterday {
        Some(today_start.saturating_sub(86_400))
    } else {
        Some(today_start)
    };
    let default_end = if yesterday {
        Some(today_start)
    } else {
        Some(now)
    };
    let (mut start, mut end) = admin_stat_bounds(&query);
    if start.is_none() {
        start = default_start;
    }
    if end.is_none() {
        end = default_end;
    }
    let server_name = if schema.has_table("v2_server") && schema.has_column("v2_server", "name") {
        "CAST(n.name AS CHAR)"
    } else {
        "''"
    };
    let join = if schema.has_table("v2_server") && schema.has_column("v2_server", "id") {
        "LEFT JOIN v2_server n ON n.id = s.server_id"
    } else {
        ""
    };
    let upload = if schema.has_column(table, "u") {
        "COALESCE(s.u, 0)"
    } else {
        "0"
    };
    let download = if schema.has_column(table, "d") {
        "COALESCE(s.d, 0)"
    } else {
        "0"
    };
    let mut sql = format!(
        "SELECT s.server_id, {server_name} AS name, SUM({upload}) AS upload, \
         SUM({download}) AS download, SUM({upload} + {download}) AS total \
         FROM {table} s {join}"
    );
    let mut conditions = Vec::new();
    if start.is_some() {
        conditions.push("s.record_at >= ?");
    }
    if end.is_some() {
        conditions.push("s.record_at < ?");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" GROUP BY s.server_id, name ORDER BY total DESC, s.server_id ASC LIMIT ?");
    let mut statement = sqlx::query(&sql);
    if let Some(start) = start {
        statement = statement.bind(start);
    }
    if let Some(end) = end {
        statement = statement.bind(end);
    }
    let rows = match statement
        .bind(admin_stat_limit(&query))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_rank_query_failed",
            );
        }
    };
    xboard_success(json!(rows
        .iter()
        .map(|row| {
            let id = row_i64(row, "server_id").unwrap_or_default();
            json!({
                "id": id,
                "server_id": id,
                "name": row_string(row, "name").filter(|value| !value.is_empty()).unwrap_or_else(|| format!("server-{id}")),
                "upload": row_i64(row, "upload").unwrap_or_default().max(0),
                "download": row_i64(row, "download").unwrap_or_default().max(0),
                "total": row_i64(row, "total").unwrap_or_default().max(0)
            })
        })
        .collect::<Vec<_>>()))
}

async fn admin_stat_server_rank_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    admin_stat_server_rank_inner(state, headers, query, false).await
}

async fn admin_stat_server_yesterday_rank_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    admin_stat_server_rank_inner(state, headers, query, true).await
}

async fn admin_stat_record_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_stat") || !schema.has_column("v2_stat", "record_at") {
        return xboard_success(json!({"data": []}));
    }
    let columns = [
        "record_at",
        "record_type",
        "order_count",
        "order_total",
        "commission_count",
        "commission_total",
        "paid_count",
        "paid_total",
        "register_count",
        "invite_count",
        "transfer_used_total",
    ];
    let projection = columns
        .iter()
        .map(|column| {
            if schema.has_column("v2_stat", column) {
                format!("CAST({column} AS CHAR) AS {column}")
            } else {
                format!("NULL AS {column}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let (start, end) = admin_stat_bounds(&query);
    let mut sql = format!("SELECT {projection} FROM v2_stat");
    let mut conditions = Vec::new();
    if start.is_some() {
        conditions.push("record_at >= ?");
    }
    if end.is_some() {
        conditions.push("record_at <= ?");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY record_at DESC LIMIT 500");
    let mut statement = sqlx::query(&sql);
    if let Some(start) = start {
        statement = statement.bind(start);
    }
    if let Some(end) = end {
        statement = statement.bind(end);
    }
    let rows = match statement.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "stat_record_query_failed",
            );
        }
    };
    xboard_success(json!({"data": rows.iter().map(|row| {
        json!({
            "record_at": json_number_or_string(row, "record_at"),
            "record_type": row_string(row, "record_type"),
            "order_count": json_number_or_string(row, "order_count"),
            "order_total": json_number_or_string(row, "order_total"),
            "commission_count": json_number_or_string(row, "commission_count"),
            "commission_total": json_number_or_string(row, "commission_total"),
            "paid_count": json_number_or_string(row, "paid_count"),
            "paid_total": json_number_or_string(row, "paid_total"),
            "register_count": json_number_or_string(row, "register_count"),
            "invite_count": json_number_or_string(row, "invite_count"),
            "transfer_used_total": row_string(row, "transfer_used_total")
        })
    }).collect::<Vec<_>>() }))
}

async fn admin_stat_user_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    admin_stat_user_inner(state, headers, query).await
}

async fn admin_stat_user_post_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(query): Json<AdminStatQuery>,
) -> Response {
    admin_stat_user_inner(state, headers, query).await
}

async fn admin_stat_user_inner(
    state: AppState,
    headers: HeaderMap,
    query: AdminStatQuery,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_stat_user") || !schema.has_column("v2_stat_user", "user_id") {
        return xboard_success(json!({"data": [], "total": 0}));
    }
    let columns = [
        "id",
        "user_id",
        "server_rate",
        "u",
        "d",
        "record_type",
        "record_at",
        "created_at",
        "updated_at",
    ];
    let projection = columns
        .iter()
        .map(|column| {
            if schema.has_column("v2_stat_user", column) {
                format!("CAST({column} AS CHAR) AS {column}")
            } else {
                format!("NULL AS {column}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut conditions = Vec::new();
    if query.user_id.is_some() {
        conditions.push("user_id = ?");
    }
    let (start, end) = admin_stat_bounds(&query);
    if start.is_some() && schema.has_column("v2_stat_user", "record_at") {
        conditions.push("record_at >= ?");
    }
    if end.is_some() && schema.has_column("v2_stat_user", "record_at") {
        conditions.push("record_at <= ?");
    }
    let mut count_sql = "SELECT COUNT(*) AS count FROM v2_stat_user".to_owned();
    let mut sql = format!("SELECT {projection} FROM v2_stat_user");
    if !conditions.is_empty() {
        let clause = format!(" WHERE {}", conditions.join(" AND "));
        count_sql.push_str(&clause);
        sql.push_str(&clause);
    }
    sql.push_str(" ORDER BY record_at DESC, id DESC LIMIT ? OFFSET ?");
    let mut count_statement = sqlx::query(&count_sql);
    let mut statement = sqlx::query(&sql);
    if let Some(user_id) = query.user_id {
        count_statement = count_statement.bind(user_id);
        statement = statement.bind(user_id);
    }
    if let Some(start) = start.filter(|_| schema.has_column("v2_stat_user", "record_at")) {
        count_statement = count_statement.bind(start);
        statement = statement.bind(start);
    }
    if let Some(end) = end.filter(|_| schema.has_column("v2_stat_user", "record_at")) {
        count_statement = count_statement.bind(end);
        statement = statement.bind(end);
    }
    let total = count_statement
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or_default();
    let rows = match statement
        .bind(admin_stat_limit(&query))
        .bind(admin_stat_offset(&query))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "stat_user_query_failed");
        }
    };
    xboard_success(json!({
        "data": rows.iter().map(|row| json!({
            "id": json_number_or_string(row, "id"),
            "user_id": json_number_or_string(row, "user_id"),
            "server_rate": json_number_or_string(row, "server_rate"),
            "u": json_number_or_string(row, "u"),
            "d": json_number_or_string(row, "d"),
            "record_type": row_string(row, "record_type"),
            "record_at": json_number_or_string(row, "record_at"),
            "created_at": json_number_or_string(row, "created_at"),
            "updated_at": json_number_or_string(row, "updated_at")
        })).collect::<Vec<_>>(),
        "total": total
    }))
}

async fn admin_stat_traffic_rank_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Path<String>,
    query: Query<AdminStatQuery>,
) -> Response {
    admin_stat_ranking_v2_path(State(state), headers, path, query).await
}

async fn admin_system_status_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_success(json!({
            "database": {"connected": false, "site": state.db_site.as_ref(), "error": state.db_error.as_ref()},
            "read_only": true,
            "queue": {"configured": false},
            "horizon": {"configured": false},
            "php_required": false,
            "redis_required": false
        }));
    };
    let database_probe = sqlx::query("SELECT 1 AS ok").fetch_one(pool).await.is_ok();
    let runtime_members = state.runtime.read().await.runtime_member_count(now_unix());
    xboard_success(json!({
        "database": {
            "connected": database_probe,
            "site": state.db_site.as_ref(),
            "mode": state.db_mode.as_ref(),
            "schema_error": state.schema.error
        },
        "read_only": read_only(&state),
        "write_enabled": state.write_enabled,
        "counts": {
            "users": count_table(pool, &state.schema, "v2_user").await.unwrap_or_default(),
            "nodes": count_table(pool, &state.schema, "v2_server").await.unwrap_or_default(),
            "orders": count_table(pool, &state.schema, "v2_order").await.unwrap_or_default(),
            "runtime_members": runtime_members
        },
        "queue": {"configured": false, "reason": "rust_control_plane_does_not_run_laravel_horizon_queue"},
        "horizon": {"configured": false, "reason": "rust_control_plane_does_not_run_laravel_horizon"},
        "php_required": false,
        "redis_required": false
    }))
}

async fn admin_system_queue_stats_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_success(json!({
        "configured": false,
        "pending": 0,
        "reserved": 0,
        "failed": 0,
        "reason": "rust_control_plane_does_not_run_laravel_horizon_queue"
    }))
}

async fn admin_system_queue_workload_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    admin_system_queue_stats_v2_path(State(state), headers, Path(_secure)).await
}

async fn admin_system_failed_jobs_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_success(json!({
        "configured": false,
        "data": [],
        "total": 0,
        "reason": "rust_control_plane_does_not_run_laravel_horizon_queue"
    }))
}

async fn admin_system_audit_log_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    admin_audit(State(state), headers).await
}

fn traffic_reset_log_json(row: &MySqlRow) -> Value {
    json!({
        "id": json_number_or_string(row, "id"),
        "user_id": json_number_or_string(row, "user_id"),
        "reset_type": row_string(row, "reset_type"),
        "reset_time": row_string(row, "reset_time").or_else(|| row_i64(row, "reset_time").map(|value| value.to_string())),
        "old_upload": json_number_or_string(row, "old_upload"),
        "old_download": json_number_or_string(row, "old_download"),
        "old_total": json_number_or_string(row, "old_total"),
        "new_upload": json_number_or_string(row, "new_upload"),
        "new_download": json_number_or_string(row, "new_download"),
        "new_total": json_number_or_string(row, "new_total"),
        "trigger_source": row_string(row, "trigger_source"),
        "metadata": parse_json_column(row, "metadata"),
        "created_at": row_string(row, "created_at").or_else(|| row_i64(row, "created_at").map(|value| value.to_string())),
        "updated_at": row_string(row, "updated_at").or_else(|| row_i64(row, "updated_at").map(|value| value.to_string()))
    })
}

fn traffic_reset_projection(schema: &SchemaSnapshot) -> String {
    [
        "id",
        "user_id",
        "reset_type",
        "reset_time",
        "old_upload",
        "old_download",
        "old_total",
        "new_upload",
        "new_download",
        "new_total",
        "trigger_source",
        "metadata",
        "created_at",
        "updated_at",
    ]
    .iter()
    .map(|column| {
        if schema.has_column("v2_traffic_reset_logs", column) {
            format!("CAST({column} AS CHAR) AS {column}")
        } else {
            format!("NULL AS {column}")
        }
    })
    .collect::<Vec<_>>()
    .join(", ")
}

async fn admin_traffic_reset_logs_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_traffic_reset_logs") {
        return xboard_success(json!({"data": [], "total": 0}));
    }
    let projection = traffic_reset_projection(&state.schema);
    let limit = admin_stat_limit(&query);
    let offset = admin_stat_offset(&query);
    let count = sqlx::query("SELECT COUNT(*) AS count FROM v2_traffic_reset_logs")
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row_i64(&row, "count"))
        .unwrap_or_default();
    let sql =
        format!("SELECT {projection} FROM v2_traffic_reset_logs ORDER BY id DESC LIMIT ? OFFSET ?");
    let rows = match sqlx::query(&sql)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "traffic_reset_log_query_failed",
            );
        }
    };
    xboard_success(json!({
        "data": rows.iter().map(traffic_reset_log_json).collect::<Vec<_>>(),
        "total": count
    }))
}

async fn admin_traffic_reset_stats_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_traffic_reset_logs") {
        return xboard_success(json!({"total": 0, "users": 0, "upload": 0, "download": 0}));
    }
    let row = sqlx::query(
        "SELECT COUNT(*) AS total, COUNT(DISTINCT user_id) AS users, \
         COALESCE(SUM(old_upload), 0) AS upload, COALESCE(SUM(old_download), 0) AS download \
         FROM v2_traffic_reset_logs",
    )
    .fetch_one(pool)
    .await;
    let Ok(row) = row else {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "traffic_reset_stats_query_failed",
        );
    };
    xboard_success(json!({
        "total": row_i64(&row, "total").unwrap_or_default(),
        "users": row_i64(&row, "users").unwrap_or_default(),
        "upload": row_i64(&row, "upload").unwrap_or_default(),
        "download": row_i64(&row, "download").unwrap_or_default(),
        "traffic": {
            "upload": row_i64(&row, "upload").unwrap_or_default(),
            "download": row_i64(&row, "download").unwrap_or_default(),
            "total": row_i64(&row, "upload").unwrap_or_default() + row_i64(&row, "download").unwrap_or_default()
        }
    }))
}

async fn admin_traffic_reset_user_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_user")
        || !state.schema.has_column("v2_user", "id")
        || !state.schema.has_column("v2_user", "u")
        || !state.schema.has_column("v2_user", "d")
    {
        return xboard_failure(StatusCode::CONFLICT, "user_traffic_schema_incompatible");
    }
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "traffic_reset_begin_failed",
            );
        }
    };
    let old = match sqlx::query("SELECT u, d FROM v2_user WHERE id = ? FOR UPDATE")
        .bind(payload.id)
        .fetch_optional(&mut *transaction)
        .await
    {
        Ok(Some(row)) => (
            row_i64(&row, "u").unwrap_or_default(),
            row_i64(&row, "d").unwrap_or_default(),
        ),
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "user_not_found"),
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "traffic_reset_user_query_failed",
            );
        }
    };
    let mut assignments = vec!["u = 0".to_owned(), "d = 0".to_owned()];
    if state.schema.has_column("v2_user", "last_reset_at") {
        assignments.push(format!(
            "last_reset_at = {}",
            epoch_or_now(&state.schema, "v2_user", "last_reset_at")
        ));
    }
    if state.schema.has_column("v2_user", "updated_at") {
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
    }
    let update_sql = format!("UPDATE v2_user SET {} WHERE id = ?", assignments.join(", "));
    if sqlx::query(&update_sql)
        .bind(payload.id)
        .execute(&mut *transaction)
        .await
        .is_err()
    {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "traffic_reset_user_update_failed",
        );
    }
    if state.schema.has_table("v2_traffic_reset_logs") {
        let insert_sql = "INSERT INTO v2_traffic_reset_logs \
            (user_id, reset_type, old_upload, old_download, old_total, new_upload, new_download, \
             new_total, trigger_source, metadata) VALUES (?, ?, ?, ?, ?, 0, 0, 0, ?, ?)";
        if sqlx::query(insert_sql)
            .bind(payload.id)
            .bind("manual")
            .bind(old.0)
            .bind(old.1)
            .bind(old.0.saturating_add(old.1))
            .bind("admin")
            .bind("{}")
            .execute(&mut *transaction)
            .await
            .is_err()
        {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "traffic_reset_log_insert_failed",
            );
        }
    }
    if transaction.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "traffic_reset_commit_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "traffic_reset.user",
        "v2_user",
        Some(payload.id),
        "success",
    )
    .await;
    xboard_success(json!({
        "id": payload.id,
        "upload": 0,
        "download": 0,
        "total": 0,
        "old_upload": old.0,
        "old_download": old.1
    }))
}

async fn admin_traffic_reset_user_history_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((_secure, user_id)): Path<(String, i64)>,
    Query(query): Query<AdminStatQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_traffic_reset_logs") {
        return xboard_success(json!({"data": [], "total": 0}));
    }
    let projection = traffic_reset_projection(&state.schema);
    let limit = admin_stat_limit(&query);
    let offset = admin_stat_offset(&query);
    let count =
        sqlx::query("SELECT COUNT(*) AS count FROM v2_traffic_reset_logs WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
    let sql = format!(
        "SELECT {projection} FROM v2_traffic_reset_logs WHERE user_id = ? ORDER BY id DESC LIMIT ? OFFSET ?"
    );
    let rows = match sqlx::query(&sql)
        .bind(user_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "traffic_reset_history_query_failed",
            );
        }
    };
    xboard_success(json!({
        "data": rows.iter().map(traffic_reset_log_json).collect::<Vec<_>>(),
        "total": count
    }))
}

fn redact_payment_config(value: Value) -> Value {
    let Some(mut object) = value.as_object().cloned() else {
        return Value::Null;
    };
    for key in [
        "key",
        "secret",
        "token",
        "password",
        "private_key",
        "api_key",
    ] {
        if object.contains_key(key) {
            object.insert(key.to_owned(), json!("***"));
        }
    }
    Value::Object(object)
}

fn payment_row_json(row: &MySqlRow) -> Value {
    let config = parse_json_column(row, "payment_config");
    let config_keys = config
        .as_object()
        .map(|object| object.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    json!({
        "id": row_i64(row, "id"),
        "name": row_string(row, "payment_name"),
        "icon": row_string(row, "payment_icon"),
        "payment": row_string(row, "payment_method"),
        "uuid": row_string(row, "payment_uuid"),
        "config": redact_payment_config(config),
        "config_keys": config_keys,
        "config_redacted": true,
        "notify_domain": row_string(row, "notify_domain"),
        "handling_fee_fixed": json_number_or_string(row, "handling_fee_fixed"),
        "handling_fee_percent": json_number_or_string(row, "handling_fee_percent"),
        "enable": json_number_or_string(row, "payment_enable").as_i64().unwrap_or_default() != 0,
        "sort": json_number_or_string(row, "payment_sort")
    })
}

fn payment_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_payment")
        && [
            "id",
            "name",
            "icon",
            "payment",
            "uuid",
            "config",
            "notify_domain",
            "handling_fee_fixed",
            "handling_fee_percent",
            "enable",
            "sort",
        ]
        .iter()
        .all(|column| schema.has_column("v2_payment", column))
}

async fn admin_payment_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !payment_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "payment_schema_incompatible");
    }
    let rows = match sqlx::query(
        "SELECT id, name AS payment_name, icon AS payment_icon, payment AS payment_method, \
         uuid AS payment_uuid, config AS payment_config, notify_domain, handling_fee_fixed, \
         handling_fee_percent, enable AS payment_enable, sort AS payment_sort \
         FROM v2_payment ORDER BY sort ASC, id ASC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_query_failed"),
    };
    xboard_success(json!(rows.iter().map(payment_row_json).collect::<Vec<_>>()))
}

async fn admin_payment_methods_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_payment") || !state.schema.has_column("v2_payment", "payment") {
        return xboard_success(json!(["EPay"]));
    }
    let rows = sqlx::query(
        "SELECT DISTINCT payment FROM v2_payment WHERE payment IS NOT NULL ORDER BY payment",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let methods = rows
        .iter()
        .filter_map(|row| row_string(row, "payment"))
        .collect::<Vec<_>>();
    xboard_success(json!(if methods.is_empty() {
        vec!["EPay".to_owned()]
    } else {
        methods
    }))
}

async fn admin_payment_form_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<PaymentFormQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let payment = query.payment.unwrap_or_else(|| "EPay".to_owned());
    if !payment.eq_ignore_ascii_case("epay") {
        return xboard_failure(StatusCode::NOT_FOUND, "payment_method_not_supported");
    }
    let _ = query.id;
    xboard_success(json!({
        "url": {"type": "string", "label": "支付网关地址", "required": true, "value": ""},
        "pid": {"type": "string", "label": "商户ID", "required": true, "value": ""},
        "key": {"type": "string", "label": "通信密钥", "required": true, "value": ""},
        "type": {"type": "string", "label": "支付类型", "required": false, "value": ""}
    }))
}

fn merged_payment_config(
    existing: Option<Value>,
    incoming: Option<Value>,
) -> Result<Value, &'static str> {
    let mut result = existing
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let Some(incoming) = incoming else {
        return Ok(Value::Object(result));
    };
    let Some(object) = incoming.as_object() else {
        return Err("payment_config_invalid");
    };
    for (key, value) in object {
        let preserve = matches!(key.as_str(), "key" | "secret" | "token" | "password")
            && value
                .as_str()
                .is_some_and(|text| text.trim().is_empty() || text.trim() == "***");
        if !preserve {
            result.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(result))
}

async fn admin_payment_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPaymentSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !payment_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "payment_schema_incompatible");
    }
    let existing = if let Some(id) = payload.id {
        match sqlx::query("SELECT config AS payment_config FROM v2_payment WHERE id = ? LIMIT 1")
            .bind(id)
            .fetch_optional(pool)
            .await
        {
            Ok(Some(row)) => Some(parse_json_column(&row, "payment_config")),
            Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "payment_not_found"),
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_query_failed");
            }
        }
    } else {
        None
    };
    let config = match merged_payment_config(existing, payload.config) {
        Ok(value) => value,
        Err(error) => return xboard_failure(StatusCode::BAD_REQUEST, error),
    };
    let config_object = config.as_object().cloned().unwrap_or_default();
    let name = match payload.name.as_deref() {
        Some(value) => match validate_text(value, "name", 255) {
            Ok(value) => value,
            Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "payment_name_invalid"),
        },
        None => String::new(),
    };
    let payment = match payload.payment.as_deref() {
        Some(value) => match validate_text(value, "payment", 64) {
            Ok(value) => value,
            Err(_) => {
                return xboard_failure(StatusCode::BAD_REQUEST, "payment_method_invalid");
            }
        },
        None => String::new(),
    };
    if (payload.id.is_none() && (name.is_empty() || payment.is_empty())) || config_object.is_empty()
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_config_required");
    }
    for key in ["url", "pid", "key"] {
        if payload.id.is_none()
            && config_object
                .get(key)
                .and_then(Value::as_str)
                .is_none_or(|value| value.trim().is_empty())
        {
            return xboard_failure(StatusCode::BAD_REQUEST, "payment_config_required");
        }
    }
    if let Some(value) = payload.handling_fee_percent
        && (!value.is_finite() || !(0.0..=100.0).contains(&value))
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_fee_invalid");
    }
    let config_text = match serde_json::to_string(&config) {
        Ok(value) => value,
        Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "payment_config_invalid"),
    };
    let mut assignments = Vec::<String>::new();
    let mut binds = Vec::<Value>::new();
    if payload.id.is_some() {
        if let Some(value) = payload.name {
            assignments.push("name = ?".to_owned());
            binds.push(json!(value));
        }
        if let Some(value) = payload.icon {
            assignments.push("icon = ?".to_owned());
            binds.push(json!(value));
        }
        if payload.payment.is_some() {
            assignments.push("payment = ?".to_owned());
            binds.push(json!(payment));
        }
        assignments.push("config = ?".to_owned());
        binds.push(json!(config_text));
        if let Some(value) = payload.notify_domain {
            assignments.push("notify_domain = ?".to_owned());
            binds.push(json!(value));
        }
        if let Some(value) = payload.handling_fee_fixed {
            assignments.push("handling_fee_fixed = ?".to_owned());
            binds.push(json!(value));
        }
        if let Some(value) = payload.handling_fee_percent {
            assignments.push("handling_fee_percent = ?".to_owned());
            binds.push(json!(value));
        }
        if let Some(value) = payload.enable {
            assignments.push("enable = ?".to_owned());
            binds.push(json!(i64::from(value)));
        }
        if let Some(value) = payload.sort {
            assignments.push("sort = ?".to_owned());
            binds.push(json!(value));
        }
        assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        let sql = format!(
            "UPDATE v2_payment SET {} WHERE id = ?",
            assignments.join(", ")
        );
        let mut query = sqlx::query(&sql);
        for value in binds {
            query = match value {
                Value::Number(value) => query.bind(value.as_f64().unwrap_or_default()),
                Value::String(value) => query.bind(value),
                _ => query.bind(value.to_string()),
            };
        }
        let result = match query
            .bind(payload.id.unwrap_or_default())
            .execute(pool)
            .await
        {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_update_failed");
            }
        };
        if result.rows_affected() != 1 {
            return xboard_failure(StatusCode::CONFLICT, "payment_not_found");
        }
        record_audit(
            &state,
            &actor,
            "payment.update",
            "payment",
            payload.id,
            "success",
        )
        .await;
        return xboard_success(json!(true));
    }
    let uuid = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let icon = payload.icon.unwrap_or_default();
    let notify_domain = payload.notify_domain.unwrap_or_default();
    let handling_fee_fixed = payload.handling_fee_fixed.unwrap_or_default();
    let handling_fee_percent = payload.handling_fee_percent.unwrap_or_default();
    let enable = i64::from(payload.enable.unwrap_or(true));
    let sort = payload.sort.unwrap_or_default();
    let created_at = epoch_or_now(&state.schema, "v2_payment", "created_at");
    let updated_at = epoch_or_now(&state.schema, "v2_payment", "updated_at");
    let insert_sql = format!(
        "INSERT INTO v2_payment (name, icon, payment, uuid, config, notify_domain, \
         handling_fee_fixed, handling_fee_percent, enable, sort, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, {}, {})",
        created_at, updated_at
    );
    let result = sqlx::query(&insert_sql)
        .bind(name)
        .bind(icon)
        .bind(payment)
        .bind(uuid)
        .bind(config_text)
        .bind(notify_domain)
        .bind(handling_fee_fixed)
        .bind(handling_fee_percent)
        .bind(enable)
        .bind(sort)
        .execute(pool)
        .await;
    let result = match result {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_create_failed");
        }
    };
    let id = result.last_insert_id() as i64;
    record_audit(
        &state,
        &actor,
        "payment.create",
        "payment",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_payment_show_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPaymentIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let update_sql = format!(
        "UPDATE v2_payment SET enable = CASE WHEN enable = 0 THEN 1 ELSE 0 END, {} WHERE id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    let result = sqlx::query(&update_sql)
        .bind(payload.id)
        .execute(pool)
        .await;
    match result {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "payment.toggle",
                "payment",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "payment_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_update_failed"),
    }
}

async fn admin_payment_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPaymentIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if state.schema.has_table("v2_order") && state.schema.has_column("v2_order", "payment_id") {
        let used = sqlx::query("SELECT COUNT(*) AS count FROM v2_order WHERE payment_id = ?")
            .bind(payload.id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
        if used > 0 {
            return xboard_failure(StatusCode::CONFLICT, "payment_has_orders");
        }
    }
    match sqlx::query("DELETE FROM v2_payment WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "payment.delete",
                "payment",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "payment_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_delete_failed"),
    }
}

async fn admin_payment_sort_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPaymentSortRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if payload.ids.len() > 500
        || payload.ids.iter().any(|id| *id <= 0)
        || payload
            .ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != payload.ids.len()
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "payment_sort_invalid");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "payment_sort_begin_failed",
            );
        }
    };
    let sort_sql = format!(
        "UPDATE v2_payment SET sort = ?, {} WHERE id = ?",
        UPDATED_AT_ASSIGNMENT_SQL
    );
    for (index, id) in payload.ids.iter().enumerate() {
        if sqlx::query(&sort_sql)
            .bind((index + 1) as i64)
            .bind(id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "payment_sort_failed");
        }
    }
    if tx.commit().await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "payment_sort_commit_failed",
        );
    }
    record_audit(&state, &actor, "payment.sort", "payment", None, "success").await;
    xboard_success(json!(true))
}

async fn admin_coupon_show_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminIdQuery>,
) -> Response {
    let Some(id) = query.id else {
        return xboard_failure(StatusCode::BAD_REQUEST, "coupon_id_required");
    };
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_coupon") {
        return xboard_failure(StatusCode::CONFLICT, "coupon_schema_incompatible");
    }
    let Some((table, fields)) = resource_definition("coupons") else {
        return xboard_failure(StatusCode::CONFLICT, "coupon_schema_incompatible");
    };
    let mut select = String::from("SELECT `id`");
    for (alias, column) in fields {
        if state.schema.has_column(table, column) {
            select.push_str(&format!(", CAST(`{column}` AS CHAR) AS `{alias}`"));
        } else {
            select.push_str(&format!(", NULL AS `{alias}`"));
        }
    }
    let row = match sqlx::query(&format!("{select} FROM `{table}` WHERE `id` = ? LIMIT 1"))
        .bind(id)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_query_failed"),
    };
    let Some(row) = row else {
        return xboard_failure(StatusCode::NOT_FOUND, "coupon_not_found");
    };
    let mut value = serde_json::Map::new();
    value.insert("id".to_owned(), json!(id));
    for (alias, _) in fields {
        let raw = row_string(&row, alias);
        let item = match *alias {
            "show" => json!(
                raw.as_deref()
                    .is_some_and(|item| item == "1" || item.eq_ignore_ascii_case("true"))
            ),
            "type" | "limit_use" | "limit_use_with_user" => raw
                .as_deref()
                .and_then(|item| item.parse::<i64>().ok())
                .map_or(Value::Null, |item| json!(item)),
            "limit_plan_ids" | "limit_period" => raw
                .as_deref()
                .and_then(|item| serde_json::from_str::<Value>(item).ok())
                .unwrap_or(Value::Null),
            _ => raw.map_or(Value::Null, |item| json!(item)),
        };
        value.insert((*alias).to_owned(), item);
    }
    xboard_success(Value::Object(value))
}

async fn admin_coupon_show_post_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    admin_coupon_show_v2_path(
        State(state),
        headers,
        Path(_secure),
        Query(AdminIdQuery {
            id: Some(payload.id),
        }),
    )
    .await
}

async fn admin_coupon_generate_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminCouponSaveRequest>,
) -> Response {
    admin_coupon_save_v2_path(State(state), headers, Path(_secure), Json(payload)).await
}

async fn admin_coupon_update_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminCouponSaveRequest>,
) -> Response {
    admin_coupon_save_v2_path(State(state), headers, Path(_secure), Json(payload)).await
}

async fn admin_coupon_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match v2_resource_page(&state, "coupons", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_coupon_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminCouponSaveRequest>,
) -> Response {
    enum CouponBind {
        Text(String),
        Number(i64),
        Decimal(f64),
    }

    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_coupon") || !schema.has_column("v2_coupon", "id") {
        return xboard_failure(StatusCode::CONFLICT, "coupon_schema_incompatible");
    }
    let mut assignments = Vec::<String>::new();
    let mut binds = Vec::<CouponBind>::new();
    if let Some(code) = payload.code.as_deref() {
        let code = match validate_text(code, "code", 128) {
            Ok(value) if !value.is_empty() => value,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "coupon_code_invalid"),
        };
        if !schema.has_column("v2_coupon", "code") {
            return xboard_failure(StatusCode::CONFLICT, "coupon_field_not_supported");
        }
        assignments.push("code = ?".to_owned());
        binds.push(CouponBind::Text(code));
    }
    if let Some(name) = payload.name.as_deref() {
        let name = match validate_text(name, "name", 255) {
            Ok(value) => value,
            Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "coupon_name_invalid"),
        };
        if !schema.has_column("v2_coupon", "name") {
            return xboard_failure(StatusCode::CONFLICT, "coupon_field_not_supported");
        }
        assignments.push("name = ?".to_owned());
        binds.push(CouponBind::Text(name));
    }
    if let Some(value) = payload.coupon_type {
        if !schema.has_column("v2_coupon", "type") || value < 0 {
            return xboard_failure(StatusCode::CONFLICT, "coupon_field_not_supported");
        }
        assignments.push("`type` = ?".to_owned());
        binds.push(CouponBind::Number(value));
    }
    if let Some(value) = payload.value {
        if !value.is_finite() || value < 0.0 || !schema.has_column("v2_coupon", "value") {
            return xboard_failure(StatusCode::BAD_REQUEST, "coupon_value_invalid");
        }
        assignments.push("value = ?".to_owned());
        if state
            .schema
            .column_types
            .get("v2_coupon")
            .and_then(|columns| columns.get("value"))
            .is_some_and(|kind| kind.to_ascii_lowercase().contains("int"))
        {
            binds.push(CouponBind::Number(value.round() as i64));
        } else {
            binds.push(CouponBind::Decimal(value));
        }
    }
    if let Some(value) = payload.show {
        if !schema.has_column("v2_coupon", "show") {
            return xboard_failure(StatusCode::CONFLICT, "coupon_field_not_supported");
        }
        assignments.push("`show` = ?".to_owned());
        binds.push(CouponBind::Number(i64::from(value)));
    }
    for (column, value) in [
        ("limit_use", payload.limit_use),
        ("limit_use_with_user", payload.limit_use_with_user),
    ] {
        if let Some(value) = value {
            if value < 0 || !schema.has_column("v2_coupon", column) {
                return xboard_failure(StatusCode::BAD_REQUEST, "coupon_limit_invalid");
            }
            assignments.push(format!("{column} = ?"));
            binds.push(CouponBind::Number(value));
        }
    }
    for (column, value) in [
        ("limit_plan_ids", payload.limit_plan_ids.as_ref()),
        ("limit_period", payload.limit_period.as_ref()),
    ] {
        if let Some(value) = value {
            if !value.is_array() || !schema.has_column("v2_coupon", column) {
                return xboard_failure(StatusCode::BAD_REQUEST, "coupon_scope_invalid");
            }
            let value = match serde_json::to_string(value) {
                Ok(value) => value,
                Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "coupon_scope_invalid"),
            };
            assignments.push(format!("{column} = ?"));
            binds.push(CouponBind::Text(value));
        }
    }
    for (column, value) in [
        ("started_at", payload.started_unix),
        ("ended_at", payload.ended_unix),
    ] {
        if let Some(value) = value {
            if value < 0 || !schema.has_column("v2_coupon", column) {
                return xboard_failure(StatusCode::BAD_REQUEST, "coupon_time_invalid");
            }
            let assignment = if schema.is_epoch_timestamp("v2_coupon", column) {
                format!("{column} = ?")
            } else {
                format!("{column} = FROM_UNIXTIME(?)")
            };
            assignments.push(assignment);
            binds.push(CouponBind::Number(value));
        }
    }
    let expected = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_coupon_update");
        }
        if schema.has_column("v2_coupon", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let mut sql = format!(
            "UPDATE v2_coupon SET {} WHERE id = ?",
            assignments.join(", ")
        );
        if expected.is_some() && schema.has_column("v2_coupon", "updated_at") {
            sql.push_str(" AND ");
            sql.push_str(UPDATED_AT_UNIX_SQL);
            sql.push_str(" = ?");
        }
        let mut query = sqlx::query(&sql);
        for bind in binds {
            query = match bind {
                CouponBind::Text(value) => query.bind(value),
                CouponBind::Number(value) => query.bind(value),
                CouponBind::Decimal(value) => query.bind(value),
            };
        }
        query = query.bind(id);
        if schema.has_column("v2_coupon", "updated_at")
            && let Some(expected) = expected
        {
            query = query.bind(expected);
        }
        let result = match query.execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_update_failed");
            }
        };
        if result.rows_affected() == 0 {
            return xboard_failure(StatusCode::CONFLICT, "coupon_not_found_or_conflict");
        }
        record_audit(
            &state,
            &actor,
            "coupon.update",
            "coupon",
            Some(id),
            "success",
        )
        .await;
        return xboard_success(json!(true));
    }
    let code = payload.code.clone().unwrap_or_else(|| {
        Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(16)
            .collect()
    });
    let name = payload.name.clone().unwrap_or_else(|| code.clone());
    let coupon_type = payload.coupon_type.unwrap_or(1);
    let value = payload.value.unwrap_or(0.0);
    if !schema.has_column("v2_coupon", "code")
        || !schema.has_column("v2_coupon", "type")
        || !schema.has_column("v2_coupon", "value")
    {
        return xboard_failure(StatusCode::CONFLICT, "coupon_schema_incompatible");
    }
    let mut columns = vec!["code", "name", "type", "value"];
    let mut values = vec!["?", "?", "?", "?"];
    let value_bind = if schema
        .column_types
        .get("v2_coupon")
        .and_then(|columns| columns.get("value"))
        .is_some_and(|kind| kind.to_ascii_lowercase().contains("int"))
    {
        CouponBind::Number(value.round() as i64)
    } else {
        CouponBind::Decimal(value)
    };
    let mut create_binds = vec![
        CouponBind::Text(code),
        CouponBind::Text(name),
        CouponBind::Number(coupon_type),
        value_bind,
    ];
    for (column, value) in [
        ("show", payload.show.map(i64::from)),
        ("limit_use", payload.limit_use),
        ("limit_use_with_user", payload.limit_use_with_user),
    ] {
        if let Some(value) = value.filter(|_| schema.has_column("v2_coupon", column)) {
            columns.push(column);
            values.push("?");
            create_binds.push(CouponBind::Number(value));
        }
    }
    for (column, value) in [
        ("limit_plan_ids", payload.limit_plan_ids.as_ref()),
        ("limit_period", payload.limit_period.as_ref()),
    ] {
        if let Some(value) = value.filter(|value| value.is_array())
            && schema.has_column("v2_coupon", column)
        {
            columns.push(column);
            values.push("?");
            create_binds.push(CouponBind::Text(
                serde_json::to_string(value).unwrap_or_else(|_| "[]".to_owned()),
            ));
        }
    }
    for (column, value) in [
        ("started_at", payload.started_unix),
        ("ended_at", payload.ended_unix),
    ] {
        let value = value.or_else(|| {
            (schema.has_column("v2_coupon", column) && matches!(column, "started_at" | "ended_at"))
                .then_some(0)
        });
        if let Some(value) = value.filter(|_| schema.has_column("v2_coupon", column)) {
            columns.push(column);
            values.push(if schema.is_epoch_timestamp("v2_coupon", column) {
                "?"
            } else {
                "FROM_UNIXTIME(?)"
            });
            create_binds.push(CouponBind::Number(value));
        }
    }
    if schema.has_column("v2_coupon", "created_at") {
        columns.push("created_at");
        values.push(epoch_or_now(schema, "v2_coupon", "created_at"));
    }
    if schema.has_column("v2_coupon", "updated_at") {
        columns.push("updated_at");
        values.push(epoch_or_now(schema, "v2_coupon", "updated_at"));
    }
    let quoted_columns = columns
        .iter()
        .map(|column| format!("`{column}`"))
        .collect::<Vec<_>>();
    let insert_sql = format!(
        "INSERT INTO v2_coupon ({}) VALUES ({})",
        quoted_columns.join(", "),
        values.join(", ")
    );
    let mut query = sqlx::query(&insert_sql);
    for bind in create_binds {
        query = match bind {
            CouponBind::Text(value) => query.bind(value),
            CouponBind::Number(value) => query.bind(value),
            CouponBind::Decimal(value) => query.bind(value),
        };
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_create_failed"),
    };
    let id = result.last_insert_id() as i64;
    record_audit(
        &state,
        &actor,
        "coupon.create",
        "coupon",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_coupon_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if state.schema.has_table("v2_order") && state.schema.has_column("v2_order", "coupon_id") {
        let used = sqlx::query("SELECT COUNT(*) AS count FROM v2_order WHERE coupon_id = ?")
            .bind(payload.id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
        if used > 0 {
            return xboard_failure(StatusCode::CONFLICT, "coupon_has_orders");
        }
    }
    match sqlx::query("DELETE FROM v2_coupon WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "coupon.delete",
                "coupon",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "coupon_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "coupon_delete_failed"),
    }
}

fn admin_gift_card_page(
    current: Option<u64>,
    page: Option<u64>,
    page_size: Option<u64>,
    per_page: Option<u64>,
    default_size: u64,
) -> (i64, i64) {
    let current = current.or(page).unwrap_or(1).clamp(1, 1_000_000) as i64;
    let per_page = page_size.or(per_page).unwrap_or(default_size).clamp(1, 500) as i64;
    (current, per_page)
}

fn gift_card_admin_schema_ready(schema: &SchemaSnapshot) -> bool {
    gift_card_schema_ready(schema)
        && schema.has_column("v2_gift_card_code", "batch_id")
        && schema.has_column("v2_gift_card_template", "admin_id")
}

fn gift_card_template_admin_json(row: &MySqlRow) -> Value {
    json!({
        "id": json_number_or_string(row, "id"),
        "name": row_string(row, "name"),
        "description": row_string(row, "description"),
        "type": json_number_or_string(row, "template_type"),
        "type_name": gift_card_type_name(row_i64(row, "template_type").unwrap_or_default()),
        "status": row_i64(row, "template_status").unwrap_or_default() != 0,
        "conditions": parse_json_column(row, "template_conditions"),
        "rewards": parse_json_column(row, "template_rewards"),
        "limits": parse_json_column(row, "template_limits"),
        "special_config": parse_json_column(row, "template_special_config"),
        "icon": row_string(row, "icon"),
        "background_image": row_string(row, "background_image"),
        "theme_color": row_string(row, "theme_color"),
        "sort": json_number_or_string(row, "sort"),
        "admin_id": json_number_or_string(row, "admin_id"),
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at"),
        "codes_count": json_number_or_string(row, "codes_count"),
        "used_count": json_number_or_string(row, "used_count"),
    })
}

async fn admin_gift_card_templates_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminGiftCardTemplateQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let (current, per_page) = admin_gift_card_page(
        query.current,
        query.page,
        query.page_size,
        query.per_page,
        15,
    );
    let mut filters = Vec::new();
    if query.template_type.is_some() {
        filters.push("t.`type` = ?");
    }
    if query.status.is_some() {
        filters.push("t.`status` = ?");
    }
    let where_sql = if filters.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", filters.join(" AND "))
    };
    let count_sql = format!("SELECT COUNT(*) AS count FROM `v2_gift_card_template` t{where_sql}");
    let mut count_query = sqlx::query(&count_sql);
    if let Some(value) = query.template_type {
        count_query = count_query.bind(value);
    }
    if let Some(value) = query.status {
        count_query = count_query.bind(value);
    }
    let total = match count_query.fetch_one(pool).await {
        Ok(row) => row_i64(&row, "count").unwrap_or_default(),
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed");
        }
    };
    let sql = format!(
        "SELECT t.`id`, t.`name`, t.`description`, t.`type` AS template_type, t.`status` AS template_status, \
         CAST(t.`conditions` AS CHAR) AS template_conditions, CAST(t.`rewards` AS CHAR) AS template_rewards, \
         CAST(t.`limits` AS CHAR) AS template_limits, CAST(t.`special_config` AS CHAR) AS template_special_config, \
         t.`icon`, t.`background_image`, t.`theme_color`, t.`sort`, t.`admin_id`, t.`created_at`, t.`updated_at`, \
         (SELECT COUNT(*) FROM `v2_gift_card_code` c WHERE c.`template_id` = t.`id`) AS codes_count, \
         (SELECT COUNT(*) FROM `v2_gift_card_usage` u WHERE u.`template_id` = t.`id`) AS used_count \
         FROM `v2_gift_card_template` t{where_sql} ORDER BY t.`sort` ASC, t.`created_at` DESC LIMIT ? OFFSET ?"
    );
    let mut statement = sqlx::query(&sql);
    if let Some(value) = query.template_type {
        statement = statement.bind(value);
    }
    if let Some(value) = query.status {
        statement = statement.bind(value);
    }
    let rows = match statement
        .bind(per_page)
        .bind((current - 1).saturating_mul(per_page))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed");
        }
    };
    xboard_success(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": if total <= 0 { 1 } else { (total + per_page - 1) / per_page },
        "data": rows.iter().map(gift_card_template_admin_json).collect::<Vec<_>>(),
    }))
}

fn gift_card_json_text(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| {
        if value.is_object() || value.is_array() {
            serde_json::to_string(value).ok()
        } else if value.is_null() {
            None
        } else {
            Some(value.to_string())
        }
    })
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.as_bytes().first() == Some(&b'#')
        && value.as_bytes()[1..]
            .iter()
            .all(|byte| byte.is_ascii_hexdigit())
}

async fn admin_gift_card_create_template_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGiftCardTemplateRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let name = match payload.name.as_deref() {
        Some(value) => match validate_text(value, "name", 255) {
            Ok(value) if !value.trim().is_empty() => value,
            _ => {
                return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_name_required");
            }
        },
        None => return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_name_required"),
    };
    let template_type = payload.template_type.unwrap_or(1);
    if ![1, 2, 3].contains(&template_type) {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_type_invalid");
    }
    let Some(rewards) = payload
        .rewards
        .as_ref()
        .filter(|value| value.is_object() || value.is_array())
        .and_then(|value| gift_card_json_text(Some(value)))
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_rewards_required");
    };
    let theme_color = payload.theme_color.unwrap_or_else(|| "#1890ff".to_owned());
    if !is_hex_color(&theme_color) {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_theme_color_invalid");
    }
    let description = payload.description;
    let conditions = gift_card_json_text(payload.conditions.as_ref());
    let limits = gift_card_json_text(payload.limits.as_ref());
    let special_config = gift_card_json_text(payload.special_config.as_ref());
    let icon = payload.icon;
    let background_image = payload.background_image;
    let sort = payload.sort.unwrap_or_default();
    let status = i64::from(payload.status.unwrap_or(true));
    let now = now_unix() as i64;
    let result = sqlx::query(
        "INSERT INTO `v2_gift_card_template` (`name`,`description`,`type`,`status`,`conditions`,`rewards`,`limits`,`special_config`,`icon`,`background_image`,`theme_color`,`sort`,`admin_id`,`created_at`,`updated_at`) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(name)
    .bind(description)
    .bind(template_type)
    .bind(status)
    .bind(conditions)
    .bind(rewards)
    .bind(limits)
    .bind(special_config)
    .bind(icon)
    .bind(background_image)
    .bind(theme_color)
    .bind(sort)
    .bind(actor.user_id)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await;
    match result {
        Ok(result) => {
            let id = result.last_insert_id() as i64;
            record_audit(
                &state,
                &actor,
                "gift_card.template.create",
                "v2_gift_card_template",
                Some(id),
                "success",
            )
            .await;
            xboard_success(json!({"id": id}))
        }
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_template_create_failed",
        ),
    }
}

async fn admin_gift_card_update_template_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGiftCardTemplateRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(id) = payload.id.filter(|id| *id > 0) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    enum TemplateBind {
        Text(String),
        Number(i64),
        OptionalText(Option<String>),
    }
    let mut assignments = Vec::new();
    let mut binds = Vec::new();
    if let Some(value) = payload.name {
        let value = match validate_text(&value, "name", 255) {
            Ok(value) if !value.trim().is_empty() => value,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_name_invalid"),
        };
        assignments.push("`name` = ?");
        binds.push(TemplateBind::Text(value));
    }
    if let Some(value) = payload.description {
        assignments.push("`description` = ?");
        binds.push(TemplateBind::Text(value));
    }
    if let Some(value) = payload.template_type {
        if ![1, 2, 3].contains(&value) {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_type_invalid");
        }
        assignments.push("`type` = ?");
        binds.push(TemplateBind::Number(value));
    }
    if let Some(value) = payload.status {
        assignments.push("`status` = ?");
        binds.push(TemplateBind::Number(i64::from(value)));
    }
    for (column, value) in [
        ("conditions", payload.conditions),
        ("rewards", payload.rewards),
        ("limits", payload.limits),
        ("special_config", payload.special_config),
    ] {
        if let Some(value) = value {
            if column == "rewards" && !(value.is_object() || value.is_array()) {
                return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_rewards_invalid");
            }
            assignments.push(match column {
                "conditions" => "`conditions` = ?",
                "rewards" => "`rewards` = ?",
                "limits" => "`limits` = ?",
                _ => "`special_config` = ?",
            });
            binds.push(TemplateBind::OptionalText(gift_card_json_text(Some(
                &value,
            ))));
        }
    }
    if let Some(value) = payload.icon {
        assignments.push("`icon` = ?");
        binds.push(TemplateBind::Text(value));
    }
    if let Some(value) = payload.background_image {
        assignments.push("`background_image` = ?");
        binds.push(TemplateBind::Text(value));
    }
    if let Some(value) = payload.theme_color {
        if !is_hex_color(&value) {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_theme_color_invalid");
        }
        assignments.push("`theme_color` = ?");
        binds.push(TemplateBind::Text(value));
    }
    if let Some(value) = payload.sort {
        if value < 0 {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_sort_invalid");
        }
        assignments.push("`sort` = ?");
        binds.push(TemplateBind::Number(value));
    }
    if assignments.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "empty_gift_card_template_update");
    }
    assignments.push("`updated_at` = ?");
    binds.push(TemplateBind::Number(now_unix() as i64));
    let sql = format!(
        "UPDATE `v2_gift_card_template` SET {} WHERE `id` = ?",
        assignments.join(", ")
    );
    let mut query = sqlx::query(&sql);
    for bind in binds {
        query = match bind {
            TemplateBind::Text(value) => query.bind(value),
            TemplateBind::Number(value) => query.bind(value),
            TemplateBind::OptionalText(value) => query.bind(value),
        };
    }
    let result = match query.bind(id).execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_template_update_failed",
            );
        }
    };
    if result.rows_affected() == 0 {
        return xboard_failure(StatusCode::NOT_FOUND, "gift_card_template_not_found");
    }
    record_audit(
        &state,
        &actor,
        "gift_card.template.update",
        "v2_gift_card_template",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_gift_card_delete_template_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let count =
        sqlx::query("SELECT COUNT(*) AS count FROM `v2_gift_card_code` WHERE `template_id` = ?")
            .bind(payload.id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
    if count > 0 {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_template_has_codes");
    }
    match sqlx::query("DELETE FROM `v2_gift_card_template` WHERE `id` = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "gift_card.template.delete",
                "v2_gift_card_template",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "gift_card_template_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_template_delete_failed",
        ),
    }
}

fn gift_card_admin_code_json(row: &MySqlRow) -> Value {
    let email = row_string(row, "user_email").map(|value| {
        let prefix = value.chars().take(3).collect::<String>();
        format!("{prefix}***@***")
    });
    let status = row_i64(row, "status").unwrap_or_default();
    let status_name = match status {
        1 => "used",
        2 => "expired",
        3 => "disabled",
        _ => "unused",
    };
    json!({
        "id": json_number_or_string(row, "id"),
        "template_id": json_number_or_string(row, "template_id"),
        "template_name": row_string(row, "template_name"),
        "code": row_string(row, "code"),
        "batch_id": row_string(row, "batch_id"),
        "status": status,
        "status_name": status_name,
        "user_id": json_number_or_string(row, "user_id"),
        "user_email": email,
        "used_at": json_number_or_string(row, "used_at"),
        "expires_at": json_number_or_string(row, "expires_at"),
        "usage_count": json_number_or_string(row, "usage_count"),
        "max_usage": json_number_or_string(row, "max_usage"),
        "created_at": json_number_or_string(row, "created_at"),
        "updated_at": json_number_or_string(row, "updated_at"),
    })
}

async fn admin_gift_card_generate_codes_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGiftCardGenerateRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    if payload.template_id <= 0 || payload.count <= 0 || payload.count > 10_000 {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_generate_count_invalid");
    }
    let max_usage = payload.max_usage.unwrap_or(1);
    if !(1..=1_000).contains(&max_usage) {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_max_usage_invalid");
    }
    let prefix = payload.prefix.unwrap_or_else(|| "GC".to_owned());
    if prefix.len() > 10
        || prefix.is_empty()
        || !prefix
            .chars()
            .all(|value| value.is_ascii_uppercase() || value.is_ascii_digit())
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_prefix_invalid");
    }
    if let Some(hours) = payload.expires_hours
        && hours <= 0
    {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_expiry_invalid");
    }
    let template = match sqlx::query(
        "SELECT `id`, `status` FROM `v2_gift_card_template` WHERE `id` = ? LIMIT 1",
    )
    .bind(payload.template_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return xboard_failure(StatusCode::NOT_FOUND, "gift_card_template_not_found"),
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_template_query_failed",
            );
        }
    };
    if row_i64(&template, "status").unwrap_or_default() == 0 {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_template_disabled");
    }
    let batch_id = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(32)
        .collect::<String>();
    let expires_at = payload
        .expires_hours
        .map(|hours| now_unix() as i64 + hours.saturating_mul(3_600));
    let now = now_unix() as i64;
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_begin_failed");
        }
    };
    let insert_sql = if state.schema.has_column("v2_gift_card_code", "batch_id") {
        "INSERT INTO `v2_gift_card_code` (`template_id`,`code`,`batch_id`,`status`,`expires_at`,`usage_count`,`max_usage`,`created_at`,`updated_at`) VALUES (?,?,?,?,?,?,?,?,?)"
    } else {
        "INSERT INTO `v2_gift_card_code` (`template_id`,`code`,`status`,`expires_at`,`usage_count`,`max_usage`,`created_at`,`updated_at`) VALUES (?,?,?,?,?,?,?,?)"
    };
    let mut generated = Vec::with_capacity(payload.count as usize);
    for _ in 0..payload.count {
        let suffix = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
        let code = format!("{prefix}{}", &suffix[..20]);
        let result = if state.schema.has_column("v2_gift_card_code", "batch_id") {
            sqlx::query(insert_sql)
                .bind(payload.template_id)
                .bind(&code)
                .bind(&batch_id)
                .bind(0_i64)
                .bind(expires_at)
                .bind(0_i64)
                .bind(max_usage)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await
        } else {
            sqlx::query(insert_sql)
                .bind(payload.template_id)
                .bind(&code)
                .bind(0_i64)
                .bind(expires_at)
                .bind(0_i64)
                .bind(max_usage)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await
        };
        if result.is_err() {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_code_create_failed",
            );
        }
        generated.push(code);
    }
    if tx.commit().await.is_err() {
        return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_commit_failed");
    }
    record_audit(
        &state,
        &actor,
        "gift_card.code.generate",
        "v2_gift_card_code",
        None,
        "success",
    )
    .await;
    if payload.download_csv.unwrap_or(false) {
        let mut text = String::from("code\n");
        text.push_str(&generated.join("\n"));
        text.push('\n');
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, HeaderValue::from_static("text/csv"))],
            text,
        )
            .into_response();
    }
    xboard_success(json!({
        "batch_id": batch_id,
        "count": generated.len(),
        "codes": generated,
    }))
}

async fn admin_gift_card_codes_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminGiftCardCodeQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let (current, per_page) = admin_gift_card_page(
        query.current,
        query.page,
        query.page_size,
        query.per_page,
        15,
    );
    let mut filters = Vec::new();
    if query.template_id.is_some() {
        filters.push("c.`template_id` = ?");
    }
    if query.batch_id.is_some() {
        filters.push("c.`batch_id` = ?");
    }
    if query.status.is_some() {
        filters.push("c.`status` = ?");
    }
    let where_sql = if filters.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", filters.join(" AND "))
    };
    let count_sql = format!("SELECT COUNT(*) AS count FROM `v2_gift_card_code` c{where_sql}");
    let mut count_query = sqlx::query(&count_sql);
    if let Some(value) = query.template_id {
        count_query = count_query.bind(value);
    }
    if let Some(value) = query.batch_id.as_deref() {
        count_query = count_query.bind(value);
    }
    if let Some(value) = query.status {
        count_query = count_query.bind(value);
    }
    let total = match count_query.fetch_one(pool).await {
        Ok(row) => row_i64(&row, "count").unwrap_or_default(),
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed");
        }
    };
    let sql = format!(
        "SELECT c.`id`, c.`template_id`, t.`name` AS template_name, c.`code`, c.`batch_id`, c.`status`, c.`user_id`, u.`email` AS user_email, c.`used_at`, c.`expires_at`, c.`usage_count`, c.`max_usage`, c.`created_at`, c.`updated_at` FROM `v2_gift_card_code` c JOIN `v2_gift_card_template` t ON t.`id` = c.`template_id` LEFT JOIN `v2_user` u ON u.`id` = c.`user_id`{where_sql} ORDER BY c.`created_at` DESC LIMIT ? OFFSET ?"
    );
    let mut statement = sqlx::query(&sql);
    if let Some(value) = query.template_id {
        statement = statement.bind(value);
    }
    if let Some(value) = query.batch_id.as_deref() {
        statement = statement.bind(value);
    }
    if let Some(value) = query.status {
        statement = statement.bind(value);
    }
    let rows = match statement
        .bind(per_page)
        .bind((current - 1).saturating_mul(per_page))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_query_failed");
        }
    };
    xboard_success(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": if total <= 0 { 1 } else { (total + per_page - 1) / per_page },
        "data": rows.iter().map(gift_card_admin_code_json).collect::<Vec<_>>(),
    }))
}

async fn admin_gift_card_toggle_code_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGiftCardCodeRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(id) = payload.id.filter(|id| *id > 0) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_code_id_required");
    };
    let Some(action) = payload.action.as_deref() else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_action_required");
    };
    let status = match action {
        "disable" => 3_i64,
        "enable" => 0_i64,
        _ => return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_action_invalid"),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let sql = format!(
        "UPDATE `v2_gift_card_code` SET `status` = ?, `updated_at` = ? WHERE `id` = ?{}",
        if action == "enable" {
            " AND `status` = 3"
        } else {
            ""
        }
    );
    match sqlx::query(&sql)
        .bind(status)
        .bind(now_unix() as i64)
        .bind(id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "gift_card.code.toggle",
                "v2_gift_card_code",
                Some(id),
                "success",
            )
            .await;
            xboard_success(
                json!({"message": if action == "enable" { "enabled" } else { "disabled" }}),
            )
        }
        Ok(_) => xboard_failure(
            StatusCode::NOT_FOUND,
            "gift_card_code_not_found_or_conflict",
        ),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_code_update_failed",
        ),
    }
}

async fn admin_gift_card_export_codes_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(batch_id) = query
        .get("batch_id")
        .filter(|value| !value.trim().is_empty())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_batch_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let rows = match sqlx::query(
        "SELECT `code` FROM `v2_gift_card_code` WHERE `batch_id` = ? ORDER BY `created_at` ASC, `id` ASC",
    )
    .bind(batch_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_export_failed"),
    };
    if rows.is_empty() {
        return xboard_failure(StatusCode::NOT_FOUND, "gift_card_batch_not_found");
    }
    let text = rows
        .iter()
        .filter_map(|row| row_string(row, "code"))
        .collect::<Vec<_>>()
        .join("\n");
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        format!("{text}\n"),
    )
        .into_response()
}

async fn admin_gift_card_update_code_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminGiftCardCodeRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(id) = payload.id.filter(|id| *id > 0) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_code_id_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let mut assignments = Vec::new();
    let mut binds = Vec::<(bool, i64)>::new();
    if let Some(value) = payload.expires_at {
        if value < 0 {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_expiry_invalid");
        }
        assignments.push("`expires_at` = ?");
        binds.push((false, value));
    }
    if let Some(value) = payload.max_usage {
        if !(1..=1_000).contains(&value) {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_max_usage_invalid");
        }
        assignments.push("`max_usage` = ?");
        binds.push((false, value));
    }
    if let Some(value) = payload.status {
        if !(0..=3).contains(&value) {
            return xboard_failure(StatusCode::BAD_REQUEST, "gift_card_status_invalid");
        }
        assignments.push("`status` = ?");
        binds.push((false, value));
    }
    if assignments.is_empty() {
        return xboard_failure(StatusCode::BAD_REQUEST, "empty_gift_card_code_update");
    }
    assignments.push("`updated_at` = ?");
    binds.push((false, now_unix() as i64));
    let sql = format!(
        "UPDATE `v2_gift_card_code` SET {} WHERE `id` = ?",
        assignments.join(", ")
    );
    let mut query = sqlx::query(&sql);
    for (_, value) in binds {
        query = query.bind(value);
    }
    let result = match query.bind(id).execute(pool).await {
        Ok(result) => result,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_code_update_failed",
            );
        }
    };
    if result.rows_affected() == 0 {
        return xboard_failure(StatusCode::NOT_FOUND, "gift_card_code_not_found");
    }
    record_audit(
        &state,
        &actor,
        "gift_card.code.update",
        "v2_gift_card_code",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_gift_card_delete_code_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let Some(row) = sqlx::query("SELECT `status` FROM `v2_gift_card_code` WHERE `id` = ? LIMIT 1")
        .bind(payload.id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
    else {
        return xboard_failure(StatusCode::NOT_FOUND, "gift_card_code_not_found");
    };
    if row_i64(&row, "status").unwrap_or_default() == 1 {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_code_used");
    }
    let used =
        sqlx::query("SELECT COUNT(*) AS count FROM `v2_gift_card_usage` WHERE `code_id` = ?")
            .bind(payload.id)
            .fetch_one(pool)
            .await
            .ok()
            .and_then(|row| row_i64(&row, "count"))
            .unwrap_or_default();
    if used > 0 {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_code_has_usage");
    }
    match sqlx::query("DELETE FROM `v2_gift_card_code` WHERE `id` = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "gift_card.code.delete",
                "v2_gift_card_code",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!({"message": "deleted"}))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "gift_card_code_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "gift_card_code_delete_failed",
        ),
    }
}

async fn admin_gift_card_usages_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminGiftCardUsageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let (current, per_page) = admin_gift_card_page(
        query.current,
        query.page,
        query.page_size,
        query.per_page,
        15,
    );
    let mut filters = Vec::new();
    if query.template_id.is_some() {
        filters.push("g.`template_id` = ?");
    }
    if query.user_id.is_some() {
        filters.push("g.`user_id` = ?");
    }
    let where_sql = if filters.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", filters.join(" AND "))
    };
    let count_sql = format!("SELECT COUNT(*) AS count FROM `v2_gift_card_usage` g{where_sql}");
    let mut count_query = sqlx::query(&count_sql);
    if let Some(value) = query.template_id {
        count_query = count_query.bind(value);
    }
    if let Some(value) = query.user_id {
        count_query = count_query.bind(value);
    }
    let total = match count_query.fetch_one(pool).await {
        Ok(row) => row_i64(&row, "count").unwrap_or_default(),
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_usage_query_failed",
            );
        }
    };
    let sql = format!(
        "SELECT g.`id`, c.`code`, t.`name` AS template_name, u.`email` AS user_email, iu.`email` AS invite_user_email, CAST(g.`rewards_given` AS CHAR) AS rewards_given, CAST(g.`invite_rewards` AS CHAR) AS invite_rewards, g.`multiplier_applied`, g.`created_at` FROM `v2_gift_card_usage` g JOIN `v2_gift_card_code` c ON c.`id` = g.`code_id` JOIN `v2_gift_card_template` t ON t.`id` = g.`template_id` JOIN `v2_user` u ON u.`id` = g.`user_id` LEFT JOIN `v2_user` iu ON iu.`id` = g.`invite_user_id`{where_sql} ORDER BY g.`created_at` DESC, g.`id` DESC LIMIT ? OFFSET ?"
    );
    let mut statement = sqlx::query(&sql);
    if let Some(value) = query.template_id {
        statement = statement.bind(value);
    }
    if let Some(value) = query.user_id {
        statement = statement.bind(value);
    }
    let rows = match statement
        .bind(per_page)
        .bind((current - 1).saturating_mul(per_page))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_usage_query_failed",
            );
        }
    };
    let data = rows
        .iter()
        .map(|row| {
            let mask = |value: Option<String>| {
                value.map(|value| {
                    let prefix = value.chars().take(3).collect::<String>();
                    format!("{prefix}***@***")
                })
            };
            json!({
                "id": json_number_or_string(row, "id"),
                "code": row_string(row, "code"),
                "template_name": row_string(row, "template_name"),
                "user_email": mask(row_string(row, "user_email")),
                "invite_user_email": mask(row_string(row, "invite_user_email")),
                "rewards_given": parse_json_column(row, "rewards_given"),
                "invite_rewards": parse_json_column(row, "invite_rewards"),
                "multiplier_applied": row_string(row, "multiplier_applied").map_or(Value::Null, |value| json!(value)),
                "created_at": json_number_or_string(row, "created_at"),
            })
        })
        .collect::<Vec<_>>();
    xboard_success(json!({
        "total": total,
        "current_page": current,
        "per_page": per_page,
        "last_page": if total <= 0 { 1 } else { (total + per_page - 1) / per_page },
        "data": data,
    }))
}

fn default_admin_gift_card_date(offset_days: i64) -> String {
    let days = now_unix() as i64 / 86_400 + offset_days;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

async fn admin_gift_card_statistics_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminGiftCardStatisticsQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !gift_card_admin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "gift_card_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let start_date = query
        .start_date
        .as_deref()
        .filter(|value| parse_admin_stat_date(value, false).is_some())
        .map(str::to_owned)
        .unwrap_or_else(|| default_admin_gift_card_date(-30));
    let end_date = query
        .end_date
        .as_deref()
        .filter(|value| parse_admin_stat_date(value, true).is_some())
        .map(str::to_owned)
        .unwrap_or_else(|| default_admin_gift_card_date(0));
    let counts = sqlx::query(
        "SELECT (SELECT COUNT(*) FROM `v2_gift_card_template`) AS templates_count, (SELECT COUNT(*) FROM `v2_gift_card_template` WHERE `status` = 1) AS active_templates_count, (SELECT COUNT(*) FROM `v2_gift_card_code`) AS codes_count, (SELECT COUNT(*) FROM `v2_gift_card_code` WHERE `status` = 1) AS used_codes_count, (SELECT COUNT(*) FROM `v2_gift_card_usage`) AS usages_count",
    )
    .fetch_one(pool)
    .await;
    let counts = match counts {
        Ok(row) => row,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_statistics_failed",
            );
        }
    };
    let daily = sqlx::query(
        "SELECT DATE(FROM_UNIXTIME(`created_at`)) AS usage_date, COUNT(*) AS count FROM `v2_gift_card_usage` WHERE DATE(FROM_UNIXTIME(`created_at`)) BETWEEN ? AND ? GROUP BY usage_date ORDER BY usage_date ASC",
    )
    .bind(&start_date)
    .bind(&end_date)
    .fetch_all(pool)
    .await;
    let daily = match daily {
        Ok(rows) => rows
            .iter()
            .map(|row| {
                json!({
                    "date": row_string(row, "usage_date"),
                    "count": json_number_or_string(row, "count"),
                })
            })
            .collect::<Vec<_>>(),
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gift_card_statistics_failed",
            );
        }
    };
    let type_rows = match sqlx::query(
        "SELECT t.`name` AS template_name, t.`type` AS template_type, COUNT(*) AS count FROM `v2_gift_card_usage` g JOIN `v2_gift_card_template` t ON t.`id` = g.`template_id` GROUP BY g.`template_id`, t.`name`, t.`type` ORDER BY count DESC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "gift_card_statistics_failed"),
    };
    let type_stats = type_rows
        .iter()
        .map(|row| {
            json!({
                "template_name": row_string(row, "template_name"),
                "type_name": gift_card_type_name(row_i64(row, "template_type").unwrap_or_default()),
                "count": json_number_or_string(row, "count"),
            })
        })
        .collect::<Vec<_>>();
    xboard_success(json!({
        "total_stats": {
            "templates_count": json_number_or_string(&counts, "templates_count"),
            "active_templates_count": json_number_or_string(&counts, "active_templates_count"),
            "codes_count": json_number_or_string(&counts, "codes_count"),
            "used_codes_count": json_number_or_string(&counts, "used_codes_count"),
            "usages_count": json_number_or_string(&counts, "usages_count"),
        },
        "daily_usages": daily,
        "type_stats": type_stats,
        "start_date": start_date,
        "end_date": end_date,
    }))
}

async fn admin_gift_card_types_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_success(json!({
        "1": "balance",
        "2": "traffic",
        "3": "plan",
        "4": "device",
        "5": "mixed",
        "99": "mystery",
    }))
}

fn mail_template_meta(
    name: &str,
) -> Option<(
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
)> {
    match name {
        "verify" => Some(("Email verification", &["name", "code", "url"], &[])),
        "notify" => Some(("Site notification", &["name", "content", "url"], &[])),
        "remindExpire" => Some(("Expiry reminder", &["name", "url"], &[])),
        "remindTraffic" => Some(("Traffic reminder", &["name", "url"], &[])),
        "mailLogin" => Some(("Email login", &["name", "link", "url"], &[])),
        _ => None,
    }
}

fn mail_template_default_subject(name: &str) -> &'static str {
    match name {
        "verify" => "{{name}} - Verification code",
        "notify" => "{{name}} - Notification",
        "remindExpire" => "{{name}} - Service expiry reminder",
        "remindTraffic" => "{{name}} - Traffic reminder",
        "mailLogin" => "{{name}} - Email login",
        _ => "{{name}}",
    }
}

fn mail_template_default_content(name: &str) -> &'static str {
    match name {
        "verify" => "Hello {{name}}, your verification code is {{code}}. Open {{url}} to continue.",
        "notify" => "Hello {{name}}, {{content}} Open {{url}} for details.",
        "remindExpire" => {
            "Hello {{name}}, your service is about to expire. Open {{url}} to renew it."
        }
        "remindTraffic" => {
            "Hello {{name}}, your traffic usage is approaching its limit. Open {{url}} for details."
        }
        "mailLogin" => {
            "Hello {{name}}, use {{link}} to sign in. Open {{url}} if the link does not work."
        }
        _ => "Hello {{name}}, open {{url}} for details.",
    }
}

fn mail_template_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_mail_templates")
        && schema.has_column("v2_mail_templates", "name")
        && schema.has_column("v2_mail_templates", "subject")
        && schema.has_column("v2_mail_templates", "content")
}

async fn admin_mail_template_list_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !mail_template_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "mail_template_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let rows = match sqlx::query("SELECT `name`, `subject`, `updated_at` FROM `v2_mail_templates`")
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mail_template_query_failed",
            );
        }
    };
    let templates = [
        "verify",
        "notify",
        "remindExpire",
        "remindTraffic",
        "mailLogin",
    ]
    .into_iter()
    .filter_map(|name| {
        let (label, _, _) = mail_template_meta(name)?;
        let row = rows
            .iter()
            .find(|row| row_string(row, "name").as_deref() == Some(name));
        Some(json!({
            "name": name,
            "label": label,
            "customized": row.is_some(),
            "subject": row.and_then(|row| row_string(row, "subject")),
            "updated_at": row.and_then(|row| row_string(row, "updated_at")),
        }))
    })
    .collect::<Vec<_>>();
    xboard_success(Value::Array(templates))
}

async fn admin_mail_template_get_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminMailTemplateQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(name) = query.name.as_deref() else {
        return xboard_failure(StatusCode::BAD_REQUEST, "mail_template_name_required");
    };
    let Some((label, required_vars, optional_vars)) = mail_template_meta(name) else {
        return xboard_failure(StatusCode::NOT_FOUND, "mail_template_not_found");
    };
    if !mail_template_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "mail_template_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let row = match sqlx::query(
        "SELECT `subject`, `content` FROM `v2_mail_templates` WHERE `name` = ? LIMIT 1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mail_template_query_failed",
            );
        }
    };
    xboard_success(json!({
        "name": name,
        "label": label,
        "required_vars": required_vars,
        "optional_vars": optional_vars,
        "customized": row.is_some(),
        "subject": row.as_ref().and_then(|row| row_string(row, "subject")).unwrap_or_else(|| mail_template_default_subject(name).to_owned()),
        "content": row.as_ref().and_then(|row| row_string(row, "content")).unwrap_or_else(|| mail_template_default_content(name).to_owned()),
    }))
}

async fn admin_mail_template_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminMailTemplateSaveRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if mail_template_meta(&payload.name).is_none() {
        return xboard_failure(StatusCode::NOT_FOUND, "mail_template_not_found");
    }
    let subject = match validate_text(&payload.subject, "subject", 255) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => return xboard_failure(StatusCode::BAD_REQUEST, "mail_template_subject_invalid"),
    };
    let content = match validate_text(&payload.content, "content", 256 * 1024) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => return xboard_failure(StatusCode::BAD_REQUEST, "mail_template_content_invalid"),
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !mail_template_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "mail_template_schema_incompatible");
    }
    let result = sqlx::query(
        "INSERT INTO `v2_mail_templates` (`name`,`subject`,`content`,`created_at`,`updated_at`) VALUES (?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP) ON DUPLICATE KEY UPDATE `subject` = VALUES(`subject`), `content` = VALUES(`content`), `updated_at` = CURRENT_TIMESTAMP",
    )
    .bind(&payload.name)
    .bind(subject)
    .bind(content)
    .execute(pool)
    .await;
    match result {
        Ok(_) => {
            record_audit(
                &state,
                &actor,
                "mail_template.save",
                "v2_mail_templates",
                None,
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "mail_template_save_failed",
        ),
    }
}

async fn admin_mail_template_reset_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminMailTemplateNameRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if mail_template_meta(&payload.name).is_none() {
        return xboard_failure(StatusCode::NOT_FOUND, "mail_template_not_found");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !mail_template_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "mail_template_schema_incompatible");
    }
    match sqlx::query("DELETE FROM `v2_mail_templates` WHERE `name` = ?")
        .bind(&payload.name)
        .execute(pool)
        .await
    {
        Ok(_) => {
            record_audit(
                &state,
                &actor,
                "mail_template.reset",
                "v2_mail_templates",
                None,
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "mail_template_reset_failed",
        ),
    }
}

async fn admin_mail_template_test_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminMailTemplateNameRequest>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if mail_template_meta(&payload.name).is_none() {
        return xboard_failure(StatusCode::NOT_FOUND, "mail_template_not_found");
    }
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "email_delivery_not_configured")
}

fn plugin_schema_ready(schema: &SchemaSnapshot) -> bool {
    schema.has_table("v2_plugins")
        && schema.has_column("v2_plugins", "code")
        && schema.has_column("v2_plugins", "name")
        && schema.has_column("v2_plugins", "type")
        && schema.has_column("v2_plugins", "version")
        && schema.has_column("v2_plugins", "is_enabled")
        && schema.has_column("v2_plugins", "config")
}

async fn admin_plugin_types_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    Json(json!({
        "data": [
            {"value": "feature", "label": "Feature", "description": "Feature extension", "icon": "plugin"},
            {"value": "payment", "label": "Payment", "description": "Payment extension", "icon": "payment"}
        ]
    }))
    .into_response()
}

async fn admin_plugin_list_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminPluginListQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !plugin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "plugin_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let mut sql = String::from(
        "SELECT `id`,`name`,`code`,`type`,`version`,`is_enabled`,CAST(`config` AS CHAR) AS plugin_config,`installed_at`,`created_at`,`updated_at` FROM `v2_plugins`",
    );
    if query.plugin_type.is_some() {
        sql.push_str(" WHERE `type` = ?");
    }
    sql.push_str(" ORDER BY `id` ASC");
    let mut statement = sqlx::query(&sql);
    if let Some(plugin_type) = query.plugin_type {
        statement = statement.bind(plugin_type);
    }
    let rows = match statement.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "plugin_query_failed"),
    };
    let plugins = rows
        .iter()
        .map(|row| {
            json!({
                "id": json_number_or_string(row, "id"),
                "name": row_string(row, "name"),
                "code": row_string(row, "code"),
                "type": row_string(row, "type"),
                "version": row_string(row, "version"),
                "is_installed": true,
                "is_enabled": row_i64(row, "is_enabled").unwrap_or_default() != 0,
                "is_protected": false,
                "can_be_deleted": false,
                "config": parse_json_column(row, "plugin_config"),
                "installed_at": row_string(row, "installed_at"),
                "created_at": row_string(row, "created_at"),
                "updated_at": row_string(row, "updated_at"),
                "runtime": "rust-control-plane",
            })
        })
        .collect::<Vec<_>>();
    Json(json!({"data": plugins})).into_response()
}

async fn admin_plugin_config_get_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<AdminPluginCodeQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let Some(code) = query
        .code
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return xboard_failure(StatusCode::BAD_REQUEST, "plugin_code_required");
    };
    if !plugin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "plugin_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let row = match sqlx::query(
        "SELECT CAST(`config` AS CHAR) AS plugin_config FROM `v2_plugins` WHERE `code` = ? LIMIT 1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => {
            return xboard_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "plugin_config_query_failed",
            );
        }
    };
    let Some(row) = row else {
        return xboard_failure(StatusCode::NOT_FOUND, "plugin_not_found");
    };
    Json(json!({"data": parse_json_column(&row, "plugin_config")})).into_response()
}

async fn admin_plugin_config_update_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminPluginConfigRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if payload.code.trim().is_empty() || !payload.config.is_object() {
        return xboard_failure(StatusCode::BAD_REQUEST, "plugin_config_invalid");
    }
    if !plugin_schema_ready(&state.schema) {
        return xboard_failure(StatusCode::CONFLICT, "plugin_schema_incompatible");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let config = match serde_json::to_string(&payload.config) {
        Ok(config) => config,
        Err(_) => return xboard_failure(StatusCode::BAD_REQUEST, "plugin_config_invalid"),
    };
    let result = sqlx::query(
        "UPDATE `v2_plugins` SET `config` = ?, `updated_at` = CURRENT_TIMESTAMP WHERE `code` = ?",
    )
    .bind(config)
    .bind(&payload.code)
    .execute(pool)
    .await;
    match result {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "plugin.config.update",
                "v2_plugins",
                None,
                "success",
            )
            .await;
            Json(json!({"message": "plugin_config_updated", "data": true})).into_response()
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "plugin_not_found"),
        Err(_) => xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "plugin_config_update_failed",
        ),
    }
}

async fn admin_plugin_runtime_post_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "plugin_runtime_not_configured")
}

fn supported_builtin_theme(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "xboard" | "default"
    )
}

fn builtin_theme_name(name: &str) -> &'static str {
    if name.trim().eq_ignore_ascii_case("default") {
        "default"
    } else {
        "Xboard"
    }
}

async fn admin_theme_list_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    let active = if let Some(pool) = state.db.as_ref() {
        database_setting(pool, &state.schema, "frontend_theme")
            .await
            .filter(|value| supported_builtin_theme(value))
            .map(|value| builtin_theme_name(&value).to_owned())
            .unwrap_or_else(|| "Xboard".to_owned())
    } else {
        "Xboard".to_owned()
    };
    xboard_success(json!({
        "themes": [{
            "name": "Xboard",
            "version": env!("CARGO_PKG_VERSION"),
            "builtin": true,
            "configurable": true,
            "can_delete": false
        }],
        "active": active
    }))
}

async fn admin_theme_config_get_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminThemeConfigRequest>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    if !supported_builtin_theme(&payload.name) {
        return xboard_failure(StatusCode::NOT_IMPLEMENTED, "theme_runtime_not_configured");
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_success(json!({}));
    };
    if !state.schema.has_table("v2_settings")
        || !state.schema.has_column("v2_settings", "name")
        || !state.schema.has_column("v2_settings", "value")
    {
        return xboard_failure(StatusCode::CONFLICT, "theme_config_schema_incompatible");
    }
    let key = format!("theme_config:{}", builtin_theme_name(&payload.name));
    let config = database_setting(pool, &state.schema, &key)
        .await
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    xboard_success(redact_config_value(&config))
}

async fn admin_theme_config_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminThemeConfigRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    if !supported_builtin_theme(&payload.name) {
        return xboard_failure(StatusCode::NOT_IMPLEMENTED, "theme_runtime_not_configured");
    }
    let Some(config) = payload.config.filter(Value::is_object) else {
        return xboard_failure(StatusCode::BAD_REQUEST, "theme_config_object_required");
    };
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    if !state.schema.has_table("v2_settings")
        || !state.schema.has_column("v2_settings", "name")
        || !state.schema.has_column("v2_settings", "value")
    {
        return xboard_failure(StatusCode::CONFLICT, "theme_config_schema_incompatible");
    }
    let serialized = match serde_json::to_string(&config) {
        Ok(value) if value.len() <= 512 * 1024 => value,
        _ => return xboard_failure(StatusCode::BAD_REQUEST, "theme_config_invalid"),
    };
    let has_updated_at = state.schema.has_column("v2_settings", "updated_at");
    let has_created_at = state.schema.has_column("v2_settings", "created_at");
    let mut columns = vec!["name", "value"];
    let mut values = vec!["?", "?"];
    if has_created_at {
        columns.push("created_at");
        values.push("CURRENT_TIMESTAMP");
    }
    if has_updated_at {
        columns.push("updated_at");
        values.push("CURRENT_TIMESTAMP");
    }
    let update_clause = if has_updated_at {
        "value = ?, updated_at = CURRENT_TIMESTAMP"
    } else {
        "value = ?"
    };
    let sql = format!(
        "INSERT INTO v2_settings ({}) VALUES ({}) ON DUPLICATE KEY UPDATE {}",
        columns.join(", "),
        values.join(", "),
        update_clause
    );
    let key = format!("theme_config:{}", builtin_theme_name(&payload.name));
    let mut statement = sqlx::query(&sql).bind(key).bind(&serialized);
    if has_updated_at {
        statement = statement.bind(&serialized);
    }
    if statement.execute(pool).await.is_err() {
        return xboard_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "theme_config_save_failed",
        );
    }
    record_audit(
        &state,
        &actor,
        "theme.config.save",
        "v2_settings",
        None,
        "success",
    )
    .await;
    xboard_success(redact_config_value(&config))
}

async fn admin_theme_runtime_post_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(_payload): Json<Value>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    xboard_failure(StatusCode::NOT_IMPLEMENTED, "theme_runtime_not_configured")
}

async fn admin_invite_fetch_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Query(query): Query<V2PageQuery>,
) -> Response {
    if let Err(response) = require_session(&headers, &state).await {
        return response;
    }
    match v2_resource_page(&state, "invites", &query).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => xboard_failure(StatusCode::CONFLICT, error),
    }
}

async fn admin_invite_save_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminInviteSaveRequest>,
) -> Response {
    enum InviteBind {
        Text(String),
        Number(i64),
    }
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    let schema = &state.schema;
    if !schema.has_table("v2_invite_code") {
        return xboard_failure(StatusCode::CONFLICT, "invite_schema_incompatible");
    }
    let mut assignments = Vec::<String>::new();
    let mut binds = Vec::<InviteBind>::new();
    if let Some(code) = payload.code.as_deref() {
        let code = match validate_text(code, "code", 128) {
            Ok(value) if !value.is_empty() => value,
            _ => return xboard_failure(StatusCode::BAD_REQUEST, "invite_code_invalid"),
        };
        assignments.push("code = ?".to_owned());
        binds.push(InviteBind::Text(code));
    }
    for (column, value) in [("user_id", payload.user_id), ("status", payload.status)] {
        if let Some(value) = value {
            if value < 0 || !schema.has_column("v2_invite_code", column) {
                return xboard_failure(StatusCode::BAD_REQUEST, "invite_field_invalid");
            }
            assignments.push(format!("{column} = ?"));
            binds.push(InviteBind::Number(value));
        }
    }
    let expected = payload.expected_updated_unix.or_else(|| {
        headers
            .get(header::IF_MATCH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim_matches('"').parse::<i64>().ok())
    });
    if let Some(id) = payload.id {
        if assignments.is_empty() {
            return xboard_failure(StatusCode::BAD_REQUEST, "empty_invite_update");
        }
        if schema.has_column("v2_invite_code", "updated_at") {
            assignments.push(UPDATED_AT_ASSIGNMENT_SQL.to_owned());
        }
        let mut sql = format!(
            "UPDATE v2_invite_code SET {} WHERE id = ?",
            assignments.join(", ")
        );
        if expected.is_some() && schema.has_column("v2_invite_code", "updated_at") {
            sql.push_str(" AND ");
            sql.push_str(UPDATED_AT_UNIX_SQL);
            sql.push_str(" = ?");
        }
        let mut query = sqlx::query(&sql);
        for bind in binds {
            query = match bind {
                InviteBind::Text(value) => query.bind(value),
                InviteBind::Number(value) => query.bind(value),
            };
        }
        query = query.bind(id);
        if schema.has_column("v2_invite_code", "updated_at")
            && let Some(expected) = expected
        {
            query = query.bind(expected);
        }
        let result = match query.execute(pool).await {
            Ok(result) => result,
            Err(_) => {
                return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "invite_update_failed");
            }
        };
        if result.rows_affected() == 0 {
            return xboard_failure(StatusCode::CONFLICT, "invite_not_found_or_conflict");
        }
        record_audit(
            &state,
            &actor,
            "invite.update",
            "invite",
            Some(id),
            "success",
        )
        .await;
        return xboard_success(json!(true));
    }
    let code = payload.code.clone().unwrap_or_else(|| {
        Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(16)
            .collect()
    });
    if !schema.has_column("v2_invite_code", "code") {
        return xboard_failure(StatusCode::CONFLICT, "invite_code_not_supported");
    }
    let mut columns = vec!["code"];
    let mut values = vec!["?"];
    let mut create_binds = vec![InviteBind::Text(code)];
    if schema.has_column("v2_invite_code", "user_id") {
        columns.push("user_id");
        values.push("?");
        create_binds.push(InviteBind::Number(payload.user_id.unwrap_or(actor.user_id)));
    }
    if schema.has_column("v2_invite_code", "status") {
        columns.push("status");
        values.push("?");
        create_binds.push(InviteBind::Number(payload.status.unwrap_or(0)));
    }
    if schema.has_column("v2_invite_code", "created_at") {
        columns.push("created_at");
        values.push(epoch_or_now(schema, "v2_invite_code", "created_at"));
    }
    if schema.has_column("v2_invite_code", "updated_at") {
        columns.push("updated_at");
        values.push(epoch_or_now(schema, "v2_invite_code", "updated_at"));
    }
    let insert_sql = format!(
        "INSERT INTO v2_invite_code ({}) VALUES ({})",
        columns.join(", "),
        values.join(", ")
    );
    let mut query = sqlx::query(&insert_sql);
    for bind in create_binds {
        query = match bind {
            InviteBind::Text(value) => query.bind(value),
            InviteBind::Number(value) => query.bind(value),
        };
    }
    let result = match query.execute(pool).await {
        Ok(result) => result,
        Err(_) => return xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "invite_create_failed"),
    };
    let id = result.last_insert_id() as i64;
    record_audit(
        &state,
        &actor,
        "invite.create",
        "invite",
        Some(id),
        "success",
    )
    .await;
    xboard_success(json!(true))
}

async fn admin_invite_drop_v2_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_secure): Path<String>,
    Json(payload): Json<AdminIdRequest>,
) -> Response {
    let actor = match require_session(&headers, &state).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if !state.write_enabled {
        return write_disabled_response(&state);
    }
    let Some(pool) = state.db.as_ref() else {
        return xboard_failure(StatusCode::SERVICE_UNAVAILABLE, "database_not_ready");
    };
    match sqlx::query("DELETE FROM v2_invite_code WHERE id = ?")
        .bind(payload.id)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            record_audit(
                &state,
                &actor,
                "invite.delete",
                "invite",
                Some(payload.id),
                "success",
            )
            .await;
            xboard_success(json!(true))
        }
        Ok(_) => xboard_failure(StatusCode::NOT_FOUND, "invite_not_found"),
        Err(_) => xboard_failure(StatusCode::INTERNAL_SERVER_ERROR, "invite_delete_failed"),
    }
}

async fn ws_status(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    let rx = state.events.subscribe();
    ws.on_upgrade(move |socket| status_socket(socket, rx))
}

async fn status_socket(mut socket: WebSocket, mut rx: broadcast::Receiver<String>) {
    let _ = socket
        .send(Message::Text(
            json!({"type":"hello","service":"7board","mode":"canary"})
                .to_string()
                .into(),
        ))
        .await;
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let msg = json!({"type":"heartbeat","ts":now_unix()}).to_string();
                if socket.send(Message::Text(msg.into())).await.is_err() { break; }
            }
            event = rx.recv() => match event {
                Ok(msg) => if socket.send(Message::Text(msg.into())).await.is_err() { break; },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = socket.send(Message::Text(json!({"type":"resync_required"}).to_string().into())).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            incoming = socket.next() => match incoming {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(Message::Ping(payload))) => { let _ = socket.send(Message::Pong(payload)).await; }
                Some(Ok(_)) => {},
                Some(Err(_)) => break,
            }
        }
    }
}

async fn ws_admin(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| admin_socket(socket, state))
}

async fn admin_socket(mut socket: WebSocket, state: AppState) {
    let first = tokio::time::timeout(Duration::from_secs(10), socket.recv()).await;
    let token = match first {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<WsAuth>(text.as_str())
            .ok()
            .filter(|auth| auth.message_type == "auth")
            .map(|auth| auth.token),
        _ => None,
    };
    let Some(token) = token else {
        let _ = socket
            .send(Message::Text(
                json!({"type":"error","error":"auth_required"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    if !session_for_token(&state, &token)
        .await
        .is_some_and(|session| session.is_admin)
    {
        let _ = socket
            .send(Message::Text(
                json!({"type":"error","error":"invalid_or_expired_session"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }
    let Some(pool) = state.db.as_ref() else {
        let _ = socket
            .send(Message::Text(
                json!({"type":"error","error":"mysql_shadow_not_ready"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };

    let mut events = state.admin_events.subscribe();
    let (mut sender, mut receiver) = socket.split();
    let _ = sender
        .send(Message::Text(
            json!({
                "type":"hello",
                "service":"7board",
                "database_site":state.db_site.as_ref(),
                "read_only":read_only(&state),
                "write_enabled":state.write_enabled
            })
            .to_string()
            .into(),
        ))
        .await;

    match read_nodes(pool, &state.schema, 0, 200).await {
        Ok(snapshot) => {
            let _ = sender
                .send(Message::Text(
                    json!({
                        "type":"node_snapshot",
                        "count":snapshot.nodes.len(),
                        "next_cursor":snapshot.next_cursor
                    })
                    .to_string()
                    .into(),
                ))
                .await;
        }
        Err(_) => {
            let _ = sender
                .send(Message::Text(
                    json!({"type":"error","error":"initial_node_query_failed"})
                        .to_string()
                        .into(),
                ))
                .await;
        }
    }

    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if !session_for_token(&state, &token)
                    .await
                    .is_some_and(|session| session.is_admin)
                {
                    let _ = sender.send(Message::Text(json!({"type":"error","error":"invalid_or_expired_session"}).to_string().into())).await;
                    break;
                }
                if sender.send(Message::Text(json!({"type":"heartbeat","ts":now_unix()}).to_string().into())).await.is_err() { break; }
            }
            event = events.recv() => match event {
                Ok(message) => if sender.send(Message::Text(message.into())).await.is_err() { break; },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if sender.send(Message::Text(json!({"type":"resync_required"}).to_string().into())).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            incoming = receiver.next() => match incoming {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(Message::Ping(payload))) => { if sender.send(Message::Pong(payload)).await.is_err() { break; } }
                Some(Ok(_)) => {},
                Some(Err(_)) => break,
            }
        }
    }
}

async fn read_nodes(
    pool: &MySqlPool,
    schema: &SchemaSnapshot,
    cursor: i64,
    limit: i64,
) -> Result<NodesResponse, sqlx::Error> {
    let sql = format!(
        "{} WHERE id > ? ORDER BY id ASC LIMIT ?",
        node_select_sql(schema)
    );
    let rows = sqlx::query(&sql)
        .bind(cursor)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let mut nodes = Vec::with_capacity(rows.len());
    for row in rows {
        nodes.push(node_row_from_row(&row, logical_id_source(schema)));
    }
    let next_cursor = if nodes.len() == limit as usize {
        nodes.last().map(|node| node.id)
    } else {
        None
    };
    Ok(NodesResponse {
        database_site: String::new(),
        read_only: true,
        count: nodes.len(),
        next_cursor,
        nodes,
    })
}

fn spawn_scheduler(state: &AppState) {
    let Some(pool) = state.db.clone() else {
        return;
    };
    let events = state.admin_events.clone();
    tokio::spawn(async move {
        let mut last_signature: Option<(i64, i64, String)> = None;
        loop {
            let row = sqlx::query(
                "SELECT CAST(COUNT(*) AS SIGNED) AS node_count, \
                 CAST(COALESCE(MAX(id), 0) AS SIGNED) AS max_id, \
                 COALESCE(CAST(MAX(updated_at) AS CHAR), '') AS max_updated \
                 FROM v2_server",
            )
            .fetch_one(&pool)
            .await;
            if let Ok(row) = row {
                let node_count = row.try_get::<i64, _>("node_count").unwrap_or_default();
                let max_id = row.try_get::<i64, _>("max_id").unwrap_or_default();
                let max_updated = row.try_get::<String, _>("max_updated").unwrap_or_default();
                let signature = (node_count, max_id, max_updated);
                if last_signature.as_ref() != Some(&signature) {
                    last_signature = Some(signature);
                    let _ = events.send(
                        json!({
                            "type":"node_change",
                            "node_count":node_count,
                            "max_id":max_id
                        })
                        .to_string(),
                    );
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn load_persisted_traffic(
    pool: &MySqlPool,
    runtime: &mut fabric::RuntimeRegistry,
) -> Result<(), String> {
    let aggregate_rows = sqlx::query(
        "SELECT logical_id, CAST(COUNT(*) AS UNSIGNED) AS accepted_batches, \
         CAST(COALESCE(SUM(record_count), 0) AS UNSIGNED) AS accepted_records, \
         CAST(COALESCE(SUM(upload_bytes), 0) AS UNSIGNED) AS upload_bytes, \
         CAST(COALESCE(SUM(download_bytes), 0) AS UNSIGNED) AS download_bytes, \
         CAST(MAX(last_sequence) AS UNSIGNED) AS last_sequence, \
         CAST(MAX(accepted_at_unix) AS UNSIGNED) AS last_batch_at_unix \
         FROM sevenboard_traffic_batches GROUP BY logical_id",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| "traffic_receipt_restore_failed".to_owned())?;
    for row in aggregate_rows {
        let logical_id = row_i64(&row, "logical_id")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let totals = fabric::TrafficTotals {
            accepted_batches: row_u64(&row, "accepted_batches").unwrap_or_default(),
            accepted_records: row_u64(&row, "accepted_records").unwrap_or_default(),
            upload_bytes: row_u64(&row, "upload_bytes").unwrap_or_default(),
            download_bytes: row_u64(&row, "download_bytes").unwrap_or_default(),
            last_sequence: row_u64(&row, "last_sequence"),
            last_batch_at_unix: row_u64(&row, "last_batch_at_unix"),
        };
        runtime.restore_traffic_totals(logical_id, totals)?;
    }

    let sequence_rows = sqlx::query(
        "SELECT member_id, node_epoch, CAST(MAX(last_sequence) AS UNSIGNED) AS last_sequence \
         FROM sevenboard_traffic_batches GROUP BY member_id, node_epoch",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| "traffic_receipt_restore_failed".to_owned())?;
    for row in sequence_rows {
        let member_id = row_i64(&row, "member_id")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let node_epoch = row_u64(&row, "node_epoch")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let last_sequence = row_u64(&row, "last_sequence")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        runtime.restore_sequence_high_water(member_id, node_epoch, last_sequence)?;
    }

    let mut receipt_rows = sqlx::query(&format!(
        "SELECT batch_id, logical_id, member_id, node_epoch, first_sequence, record_count, \
         upload_bytes, download_bytes, accepted_at_unix \
         FROM sevenboard_traffic_batches \
         ORDER BY accepted_at_unix DESC, created_at DESC, batch_id DESC \
         LIMIT {}",
        fabric::MAX_TRAFFIC_RECEIPTS
    ))
    .fetch_all(pool)
    .await
    .map_err(|_| "traffic_receipt_restore_failed".to_owned())?;
    receipt_rows.reverse();
    for row in receipt_rows {
        let batch_id = row_string(&row, "batch_id")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let logical_id = row_i64(&row, "logical_id")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let member_id = row_i64(&row, "member_id")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let node_epoch = row_u64(&row, "node_epoch")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let first_sequence = row_u64(&row, "first_sequence")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let accepted_records = row_u64(&row, "record_count")
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let upload_bytes = row_u64(&row, "upload_bytes")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let download_bytes = row_u64(&row, "download_bytes")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        let accepted_at_unix = row_u64(&row, "accepted_at_unix")
            .ok_or_else(|| "traffic_receipt_restore_failed".to_owned())?;
        runtime.restore_traffic_receipt(fabric::PersistedTrafficReceipt {
            batch_id,
            logical_id,
            member_id,
            node_epoch,
            first_sequence,
            accepted_records,
            upload_bytes,
            download_bytes,
            accepted_at_unix,
        })?;
    }
    Ok(())
}

async fn build_state() -> AppState {
    let db_mode: Arc<str> = env::var("SEVENBOARD_DB_MODE")
        .unwrap_or_else(|_| "unconfigured".to_owned())
        .into();
    let db_site: Arc<str> = env::var("SEVENBOARD_DB_SITE")
        .unwrap_or_else(|_| "unconfigured".to_owned())
        .into();
    let max_connections = env::var("SEVENBOARD_DB_MAX_CONNECTIONS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(4)
        .clamp(1, 16);
    let (db, db_error) = if matches!(db_mode.as_ref(), "mysql-shadow" | "mysql-write") {
        match env::var("SEVENBOARD_DB_URL") {
            Ok(url) if !url.trim().is_empty() => {
                match connect_shadow_db(&url, max_connections).await {
                    Ok(pool) => (Some(pool), "connected"),
                    Err(error) => {
                        let kind = match error {
                            sqlx::Error::Database(_) => {
                                "database authentication or selection failed"
                            }
                            sqlx::Error::Configuration(_) => "connection URL configuration failed",
                            sqlx::Error::Tls(_) => "TLS connection failed",
                            sqlx::Error::Io(_) => "network I/O failed",
                            sqlx::Error::PoolTimedOut => "connection pool timeout",
                            sqlx::Error::Protocol(_) => "MySQL protocol failed",
                            _ => "connection failed",
                        };
                        (None, kind)
                    }
                }
            }
            _ => (None, "not configured"),
        }
    } else {
        (None, "database mode disabled")
    };
    let schema = match db.as_ref() {
        Some(pool) => inspect_schema(pool).await,
        None => SchemaSnapshot::default(),
    };
    let write_enabled = db_mode.as_ref() == "mysql-write"
        && parse_bool_env("SEVENBOARD_WRITE_ENABLED")
        && db.is_some()
        && schema.error.is_none();
    let mut runtime_registry = fabric::RuntimeRegistry::default();
    let traffic_receipts_persistent = if write_enabled
        && schema.has_table("sevenboard_traffic_batches")
        && schema.has_column("sevenboard_traffic_batches", "payload_sha256")
    {
        match db.as_ref() {
            Some(pool) => load_persisted_traffic(pool, &mut runtime_registry)
                .await
                .is_ok(),
            None => false,
        }
    } else {
        false
    };
    let mut audit_buffer = VecDeque::new();
    let mut audit_persistence = if schema.has_table("sevenboard_audit_events") {
        if write_enabled {
            "mysql"
        } else {
            "mysql-readonly"
        }
    } else {
        "bounded-process-buffer"
    };
    if schema.has_table("sevenboard_audit_events") {
        if let Some(pool) = db.as_ref() {
            if load_persisted_audit(pool, &mut audit_buffer).await.is_err() {
                audit_buffer.clear();
                audit_persistence = "bounded-process-buffer";
            }
        } else {
            audit_persistence = "bounded-process-buffer";
        }
    }
    let (events, _) = broadcast::channel(1024);
    let (admin_events, _) = broadcast::channel(64);
    AppState {
        build_id: BUILD_ID,
        started_at: now_unix(),
        db_mode,
        db_site,
        db,
        db_error: db_error.into(),
        write_enabled,
        schema: Arc::new(schema),
        sessions: Arc::new(RwLock::new(HashMap::new())),
        idempotency: Arc::new(RwLock::new(HashMap::new())),
        audit: Arc::new(RwLock::new(audit_buffer)),
        audit_persistence: audit_persistence.into(),
        runtime: Arc::new(RwLock::new(runtime_registry)),
        traffic_receipts_persistent,
        flash_machines: Arc::new(RwLock::new(HashMap::new())),
        events,
        admin_events,
    }
}

async fn inspect_schema(pool: &MySqlPool) -> SchemaSnapshot {
    let rows = sqlx::query(
        "SELECT TABLE_NAME AS table_name, COLUMN_NAME AS column_name, DATA_TYPE AS data_type \
         FROM information_schema.COLUMNS \
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME IN \
         ('v2_user','v2_server','v2_server_group','v2_server_route','v2_order','v2_plan','v2_payment','v2_coupon','v2_invite_code','v2_commission_log','v2_notice','v2_knowledge','v2_settings','v2_ticket','v2_ticket_message','v2_gift_card_code','v2_gift_card_template','v2_gift_card_usage','v2_mail_templates','v2_plugins','v2_stat','v2_stat_user','v2_subscribe_templates','v2_server_machine','v2_server_stat','v2_stat_server','v2_traffic_reset_logs','v2_server_machine_load_history','sevenboard_traffic_batches','sevenboard_audit_events') \
         ORDER BY TABLE_NAME, ORDINAL_POSITION",
    )
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => {
            let mut tables = BTreeMap::<String, Vec<String>>::new();
            let mut column_types = BTreeMap::<String, BTreeMap<String, String>>::new();
            for row in rows {
                if let (Ok(table), Ok(column)) = (
                    row.try_get::<String, _>("table_name"),
                    row.try_get::<String, _>("column_name"),
                ) {
                    tables
                        .entry(table.clone())
                        .or_default()
                        .push(column.clone());
                    if let Ok(data_type) = row.try_get::<String, _>("data_type") {
                        column_types
                            .entry(table)
                            .or_default()
                            .insert(column, data_type);
                    }
                }
            }
            SchemaSnapshot {
                checked_at: now_unix(),
                tables,
                column_types,
                error: None,
            }
        }
        Err(_) => SchemaSnapshot {
            checked_at: now_unix(),
            tables: BTreeMap::new(),
            column_types: BTreeMap::new(),
            error: Some("schema_inspection_failed".to_owned()),
        },
    }
}

async fn connect_shadow_db(url: &str, max_connections: u32) -> Result<MySqlPool, sqlx::Error> {
    let pool = MySqlPoolOptions::new()
        .min_connections(0)
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect(url)
        .await?;
    sqlx::query("SELECT 1").execute(&pool).await?;
    Ok(pool)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let bind: SocketAddr = env::var("SEVENBOARD_BIND")
        .unwrap_or_else(|_| "127.0.0.1:18120".to_owned())
        .parse()?;
    let state = build_state().await;
    spawn_scheduler(&state);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    eprintln!(
        "7Board canary build={} listening={} db_mode={} db_site={} db_connected={}",
        BUILD_ID,
        bind,
        state.db_mode,
        state.db_site,
        state.db.is_some()
    );
    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state(mode: &str) -> AppState {
        let (events, _) = broadcast::channel(2);
        let (admin_events, _) = broadcast::channel(2);
        AppState {
            build_id: "test",
            started_at: now_unix(),
            db_mode: mode.into(),
            db_site: "test".into(),
            db: None,
            db_error: "test".into(),
            write_enabled: false,
            schema: Arc::new(SchemaSnapshot::default()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            idempotency: Arc::new(RwLock::new(HashMap::new())),
            audit: Arc::new(RwLock::new(VecDeque::new())),
            audit_persistence: "bounded-process-buffer".into(),
            runtime: Arc::new(RwLock::new(fabric::RuntimeRegistry::default())),
            traffic_receipts_persistent: false,
            flash_machines: Arc::new(RwLock::new(HashMap::new())),
            events,
            admin_events,
        }
    }

    #[tokio::test]
    async fn health_is_rust_canary() {
        let response = app(state("unconfigured"))
            .oneshot(
                axum::http::Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["service"], "7board");
        assert_eq!(value["runtime"], "rust");
    }

    #[tokio::test]
    async fn ready_does_not_claim_database_without_shadow_mode() {
        let response = app(state("unconfigured"))
            .oneshot(
                axum::http::Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn php_bcrypt_default_and_legacy_hashes_are_supported() {
        let bcrypt_hash = bcrypt::hash("secret", bcrypt::DEFAULT_COST).unwrap();
        assert!(php_compatible_password_verify(
            None,
            None,
            "secret",
            &bcrypt_hash
        ));
        assert!(!php_compatible_password_verify(
            None,
            None,
            "wrong",
            &bcrypt_hash
        ));
        let mut md5 = Md5::new();
        md5.update(b"secret");
        let md5_hash = format!("{:x}", md5.finalize());
        assert!(php_compatible_password_verify(
            Some("md5"),
            None,
            "secret",
            &md5_hash
        ));
    }

    #[test]
    fn epay_signature_matches_php_sorted_url_decode_contract() {
        let params = BTreeMap::from([
            ("money".to_owned(), "12.34".to_owned()),
            ("name".to_owned(), "ORDER-7".to_owned()),
            (
                "notify_url".to_owned(),
                "https://example.test/callback?a=1&b=two words".to_owned(),
            ),
            ("out_trade_no".to_owned(), "ORDER-7".to_owned()),
            ("pid".to_owned(), "1000".to_owned()),
            (
                "return_url".to_owned(),
                "https://example.test/#/order/ORDER-7".to_owned(),
            ),
            ("type".to_owned(), "alipay".to_owned()),
        ]);
        assert_eq!(
            php_sorted_query(&params),
            "money=12.34&name=ORDER-7&notify_url=https://example.test/callback?a=1&b=two words&out_trade_no=ORDER-7&pid=1000&return_url=https://example.test/#/order/ORDER-7&type=alipay"
        );
        assert_eq!(
            epay_signature(&params, "secret-key"),
            "96a12b0c402b28e37049d49ffaa73ad8"
        );
    }

    #[test]
    fn epay_amount_parser_rejects_invalid_values_and_rounds_cents() {
        assert_eq!(decimal_amount_cents("12.34"), Some(1234));
        assert_eq!(decimal_amount_cents("0.005"), Some(1));
        assert_eq!(decimal_amount_cents("-1"), None);
        assert_eq!(decimal_amount_cents("nan"), None);
        assert_eq!(decimal_amount_cents(""), None);
    }

    #[test]
    fn write_mode_requires_explicit_database_mode_and_flag() {
        assert!(!parse_bool_env("SEVENBOARD_TEST_WRITE_FLAG_NEVER_SET"));
        assert!(read_only(&state("mysql-shadow")));
        assert!(validate_port(1, "port").is_ok());
        assert!(validate_port(65_535, "port").is_ok());
        assert!(validate_port(0, "port").is_err());
        assert!(validate_text("node-a", "name", 255).is_ok());
        assert!(validate_text("\n", "name", 255).is_err());
    }

    #[test]
    fn schema_snapshot_reports_tables_and_columns_without_guessing() {
        let mut tables = BTreeMap::new();
        tables.insert(
            "v2_server".to_owned(),
            vec!["id".to_owned(), "name".to_owned()],
        );
        let snapshot = SchemaSnapshot {
            checked_at: 1,
            tables,
            column_types: BTreeMap::new(),
            error: None,
        };
        assert!(snapshot.has_table("v2_server"));
        assert!(snapshot.has_column("v2_server", "name"));
        assert!(!snapshot.has_column("v2_server", "protocol_settings"));
        assert!(!snapshot.has_table("v2_user"));
    }

    #[test]
    fn logical_mapping_prefers_mcid_and_falls_back_explicitly() {
        let mut tables = BTreeMap::new();
        tables.insert(
            "v2_server".to_owned(),
            vec!["id".to_owned(), "machine_id".to_owned(), "mcid".to_owned()],
        );
        let snapshot = SchemaSnapshot {
            checked_at: 1,
            tables,
            column_types: BTreeMap::new(),
            error: None,
        };
        assert_eq!(logical_id_source(&snapshot), "mcid");
        assert!(node_select_sql(&snapshot).contains("CAST(COALESCE"));

        let mut parent_tables = BTreeMap::new();
        parent_tables.insert(
            "v2_server".to_owned(),
            vec![
                "id".to_owned(),
                "machine_id".to_owned(),
                "parent_id".to_owned(),
            ],
        );
        let parent_snapshot = SchemaSnapshot {
            checked_at: 1,
            tables: parent_tables,
            column_types: BTreeMap::new(),
            error: None,
        };
        assert_eq!(logical_id_source(&parent_snapshot), "parent_id");

        let mut fallback_tables = BTreeMap::new();
        fallback_tables.insert("v2_server".to_owned(), vec!["id".to_owned()]);
        let fallback = SchemaSnapshot {
            checked_at: 1,
            tables: fallback_tables,
            column_types: BTreeMap::new(),
            error: None,
        };
        assert_eq!(logical_id_source(&fallback), "self_id");
    }

    #[test]
    fn flash_group_ids_accepts_json_strings_and_deduplicates() {
        assert_eq!(flash_group_ids(&json!(["7", 7, 0, -1, null])), vec![7]);
        assert_eq!(
            flash_group_ids(&Value::String("[\"2\",\"3\",\"2\"]".to_owned())),
            vec![2, 3]
        );
    }

    #[test]
    fn legacy_flash_auth_accepts_body_or_query_shape() {
        let body = flash::Auth {
            token: None,
            machine_id: None,
            node_id: Some(7),
            node_type: None,
        };
        let query = flash::Auth {
            token: Some("query-token".to_owned()),
            machine_id: Some(42),
            node_id: None,
            node_type: Some("vless".to_owned()),
        };
        let merged = merge_flash_auth(body, query);
        assert_eq!(merged.token.as_deref(), Some("query-token"));
        assert_eq!(merged.machine_id, Some(42));
        assert_eq!(merged.node_id, Some(7));
        assert_eq!(merged.node_type.as_deref(), Some("vless"));
    }

    #[test]
    fn node_projection_includes_group_ids_when_schema_has_column() {
        let mut tables = BTreeMap::new();
        tables.insert(
            "v2_server".to_owned(),
            vec![
                "id".to_owned(),
                "parent_id".to_owned(),
                "group_ids".to_owned(),
            ],
        );
        let sql = node_select_sql(&SchemaSnapshot {
            checked_at: 1,
            tables,
            column_types: BTreeMap::new(),
            error: None,
        });
        assert!(sql.contains("node_group_ids"));
    }

    #[test]
    fn node_config_patches_merge_without_exposing_secrets() {
        let merged = merge_config_patch(
            json!({"network": "tcp", "tls": 1}),
            json!({"network": "ws", "auto_tls": true}),
            "protocol_settings",
        )
        .unwrap();
        assert_eq!(merged["network"], "ws");
        assert_eq!(merged["tls"], 1);
        assert_eq!(merged["auto_tls"], true);

        let redacted = redact_config_value(&json!({
            "password": "never-return-this",
            "nested": {"private_key": "never-return-this-either"},
            "dns_env_refs": {"API_TOKEN": "SEVENBOARD_DNS_TOKEN"}
        }));
        assert_eq!(redacted["password"], "[REDACTED]");
        assert_eq!(redacted["nested"]["private_key"], "[REDACTED]");
        assert_eq!(
            redacted["dns_env_refs"]["API_TOKEN"],
            "SEVENBOARD_DNS_TOKEN"
        );
    }

    #[test]
    fn node_config_patches_reject_secrets_and_non_objects() {
        assert_eq!(
            merge_config_patch(
                json!({}),
                json!({"private_key": "inline-secret"}),
                "protocol_settings"
            )
            .unwrap_err(),
            "protocol_settings_secret_value_must_use_reference"
        );
        assert_eq!(
            merge_config_patch(json!({}), json!(true), "protocol_settings").unwrap_err(),
            "protocol_settings_must_be_object_or_null"
        );
        assert_eq!(
            validate_json_array(json!({"secret": "inline-secret"}), "custom_routes").unwrap_err(),
            "custom_routes_must_be_array"
        );
    }

    #[test]
    fn group_id_patch_is_positive_and_deduplicated() {
        assert_eq!(validate_group_ids(json!(["7", 7, 8])).unwrap(), "[7,8]");
        assert_eq!(
            validate_group_ids(json!([0])).unwrap_err(),
            "group_ids_must_contain_positive_integers"
        );
        assert_eq!(
            validate_group_ids(json!(["not-a-group"])).unwrap_err(),
            "group_ids_must_contain_positive_integers"
        );
    }

    #[tokio::test]
    async fn write_gate_returns_structured_error() {
        let response = write_disabled_response(&state("mysql-shadow"));
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"], "write_apis_disabled");
        assert_eq!(value["read_only"], true);
    }
}
