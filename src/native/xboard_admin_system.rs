//! 对照上游 V2/Admin/SystemController::{getSystemStatus,getQueueStats,getQueueWorkload,
//! getHorizonFailedJobs} 与 Horizon MasterSupervisorController@index（getQueueMasters）。
//! 有意差异：7Board 没有 Laravel 调度器/Horizon/Redis。全部数据来自真实的 PostgreSQL 队列表：
//! `job_runs`（按 kind 视作队列）与 `mail_outbox`（队列名 `mail`）。没有常驻队列 worker 时
//! `horizon`/`status` 如实为 false、`processes` 为 0；`schedule` 以最近 120 秒内是否有 job_runs
//! 完成判定，`schedule_last_runtime` 为最后一次完成时间。getQueueMasters 返回当前服务进程
//! （真实 pid/启动时间），不伪造 supervisor。失败任务不返回 payload/邮件变量（可能含验证码）。
//! 有意差异（失败计数窗口）：上游 `countRecentlyFailed()` 以失败时刻落在
//! `horizon.trim.recent_failed`（默认 10080 分钟）内计数；`job_runs` 没有独立 failed_at，
//! 因此失败时刻取 `COALESCE(finished_at, created_at)`（`mail_outbox` 的 finished 位为
//! `sent_at`，失败的邮件为空，退回 created_at）。`recentJobs` 仍按 created_at（上游 recent
//! 列表记录入队时刻），`jobsPerMinute` 按 finished_at 落在最近一分钟。
//! getQueueWorkload 的队列清单来自真实 PostgreSQL 队列（`job_runs` 按 kind、`mail_outbox` 记为
//! `mail`），不是 Horizon 的配置队列；`length`/`wait` 只统计**已到期可运行**的 pending 行
//! （`status='queued' AND available_at <= now()`），延后重试尚未到期的行不算待处理工作，
//! 因此 `wait` 用「最早可运行 pending 行的入队间隔」而非 Horizon 的吞吐估算；`processes` 恒为
//! 0、`split_queues` 恒为 null（7Board 无 Redis 队列分片），字段集合与上游 Horizon 一致。
//! getSystemStatus 在 `schedule`/`horizon`/`schedule_last_runtime` 之外额外返回
//! `database`/`schema_version`/`expected_schema_version`/`build_id`/`started_at`/`uptime_seconds`
//! 作为自证字段（上游无）；`schedule_last_runtime` 取最近一次 `job_runs` 完成时刻而非调度器缓存。
//! 在线更新（上游 update/check、update/execute，已在上游路由中注释）明确拒绝：7Board 通过部署
//! 流水线发布，管理端不能执行代码更新。
use super::*;
use std::sync::OnceLock;

static STARTED: OnceLock<i64> = OnceLock::new();
/// Records process start; called when the router is built.
pub(crate) fn mark_process_started() {
    STARTED.get_or_init(unix_now);
}

const RECENT_MINUTES: i64 = 60;
const FAILED_MINUTES: i64 = 10080;

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}
async fn system_admin(state: &AppState, headers: &HeaderMap) -> Result<PgPool, Response> {
    let pool = state.pool.clone().ok_or_else(unavailable)?;
    xboard_admin_access(headers, &pool, "settings.manage").await?;
    Ok(pool)
}

fn capability(name: &'static str, issue: Option<&'static str>) -> Value {
    json!({"name": name, "ok": issue.is_none(), "reason": issue.unwrap_or("ok")})
}

/// 原生扩展：只检查配置能否加载，不发送邮件，不探测外部服务。
pub(crate) async fn xboard_admin_config_check(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    use super::config_check::{ConfigIssue, current_issues};

    let pool = match system_admin(&state, &headers).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let issues = current_issues();
    let key = issues
        .contains(&ConfigIssue::SubscriptionKey)
        .then_some("subscription_key_invalid");
    let base = issues
        .contains(&ConfigIssue::PublicUrl)
        .then_some("public_url_invalid");
    let subscription = match (key, base) {
        (Some(_), Some(_)) => Some("subscription_key_and_public_url_invalid"),
        _ => key.or(base),
    };
    let mail = load_smtp(&pool).await.err();
    passport_ok(json!([
        capability("login", key),
        capability("subscription", subscription),
        capability("payment_callback", base),
        capability("mail", mail),
    ]))
}

/// Unified queue view: job_runs by kind + mail_outbox as `mail`.
const QUEUE_SQL: &str = "SELECT kind AS queue, status, available_at, started_at, finished_at, created_at, last_error, attempts, id::text AS id \
     FROM job_runs WHERE tenant_id=sevenboard_tenant_or_null() \
     UNION ALL SELECT 'mail', CASE status WHEN 'sending' THEN 'running' WHEN 'sent' THEN 'succeeded' ELSE status END, \
     available_at, NULL, sent_at, created_at, last_error, attempts, id::text FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null()";

async fn last_finished(pool: &PgPool) -> Result<Option<i64>, SqlxError> {
    db_query("SELECT EXTRACT(EPOCH FROM max(finished_at))::bigint FROM job_runs WHERE tenant_id=sevenboard_tenant_or_null()")
        .fetch_one(pool)
        .await
        .map(|r| r.get(0))
}

pub(crate) async fn xboard_admin_system_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let pool = match system_admin(&state, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let last = match last_finished(&pool).await {
        Ok(v) => v,
        Err(_) => return unavailable(),
    };
    let schema: Option<i64> =
        db_query("SELECT (value->>'version')::bigint FROM app_settings WHERE key='schema'")
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.get(0));
    let started = STARTED.get().copied();
    passport_ok(json!({
        "schedule": last.is_some_and(|t| unix_now() - 120 < t),
        "horizon": false,
        "schedule_last_runtime": last,
        "database": true,
        "schema_version": schema,
        "expected_schema_version": CURRENT_SCHEMA_VERSION,
        "build_id": state.build_id.as_ref(),
        "started_at": started,
        "uptime_seconds": started.map(|s| unix_now() - s),
    }))
}

pub(crate) async fn xboard_admin_queue_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let pool = match system_admin(&state, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let sql = format!(
        "WITH q AS ({QUEUE_SQL}) SELECT \
         (SELECT count(*) FROM q WHERE status='failed' AND COALESCE(finished_at, created_at) > now() - make_interval(mins => $1))::bigint AS failed, \
         (SELECT count(*) FROM q WHERE finished_at > now() - interval '1 minute')::bigint AS per_minute, \
         (SELECT count(*) FROM q WHERE created_at > now() - make_interval(mins => $2))::bigint AS recent, \
         (SELECT queue FROM q WHERE finished_at IS NOT NULL AND started_at IS NOT NULL GROUP BY queue ORDER BY avg(finished_at-started_at) DESC LIMIT 1) AS max_runtime, \
         (SELECT queue FROM q WHERE finished_at > now() - interval '1 hour' GROUP BY queue ORDER BY count(*) DESC LIMIT 1) AS max_throughput, \
         (SELECT queue FROM q WHERE status='queued' GROUP BY queue ORDER BY min(available_at) LIMIT 1) AS wait_queue, \
         (SELECT GREATEST(0, EXTRACT(EPOCH FROM now()-min(available_at)))::bigint FROM q WHERE status='queued') AS wait_seconds"
    );
    let row = match db_query(&sql)
        .bind(FAILED_MINUTES as i32)
        .bind(RECENT_MINUTES as i32)
        .fetch_one(&pool)
        .await
    {
        Ok(r) => r,
        Err(_) => return unavailable(),
    };
    let mut wait = serde_json::Map::new();
    if let Some(q) = row.get::<Option<String>, _>("wait_queue") {
        wait.insert(
            format!("postgres:{q}"),
            json!(row.get::<Option<i64>, _>("wait_seconds").unwrap_or(0)),
        );
    }
    passport_ok(json!({
        "failedJobs": row.get::<i64, _>("failed"),
        "jobsPerMinute": row.get::<i64, _>("per_minute"),
        "pausedMasters": 0,
        "periods": {"failedJobs": FAILED_MINUTES, "recentJobs": RECENT_MINUTES},
        "processes": 0,
        "queueWithMaxRuntime": row.get::<Option<String>, _>("max_runtime"),
        "queueWithMaxThroughput": row.get::<Option<String>, _>("max_throughput"),
        "recentJobs": row.get::<i64, _>("recent"),
        "status": false,
        "wait": wait,
    }))
}

pub(crate) async fn xboard_admin_queue_workload(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let pool = match system_admin(&state, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let sql = format!(
        "WITH q AS ({QUEUE_SQL}) SELECT queue, \
         count(*) FILTER (WHERE status='queued' AND available_at <= now())::bigint AS length, \
         COALESCE(GREATEST(0, EXTRACT(EPOCH FROM now()-min(available_at) FILTER (WHERE status='queued' AND available_at <= now())))::bigint, 0) AS wait \
         FROM q GROUP BY queue ORDER BY queue"
    );
    match db_query(&sql).fetch_all(&pool).await {
        Ok(rows) => passport_ok(json!(rows.iter().map(|r| json!({"name": r.get::<String, _>("queue"), "length": r.get::<i64, _>("length"), "wait": r.get::<i64, _>("wait"), "processes": 0, "split_queues": null})).collect::<Vec<_>>())),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn xboard_admin_queue_masters(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = system_admin(&state, &headers).await {
        return r;
    }
    let name = std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "7board".into());
    passport_ok(json!([{
        "name": name, "pid": std::process::id(), "status": "running", "build_id": state.build_id.as_ref(),
        "started_at": STARTED.get().copied(), "supervisors": [],
    }]))
}

#[derive(Deserialize, Default)]
pub(crate) struct FailedJobsQuery {
    pub(crate) current: Option<String>,
    pub(crate) page_size: Option<String>,
}
pub(crate) async fn xboard_admin_failed_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<FailedJobsQuery>,
) -> Response {
    let pool = match system_admin(&state, &headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let current = q
        .current
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1)
        .clamp(1, 100_000);
    let size = q
        .page_size
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(10, 100);
    let total_sql =
        format!("WITH q AS ({QUEUE_SQL}) SELECT count(*)::bigint FROM q WHERE status='failed'");
    let page_sql = format!(
        "WITH q AS ({QUEUE_SQL}) SELECT id, queue, attempts, left(COALESCE(last_error,''), 2000) AS exception, \
         EXTRACT(EPOCH FROM COALESCE(finished_at, available_at, created_at))::bigint AS failed_at \
         FROM q WHERE status='failed' ORDER BY COALESCE(finished_at, available_at, created_at) DESC, id LIMIT $1 OFFSET $2"
    );
    let total: i64 = match db_query(&total_sql).fetch_one(&pool).await {
        Ok(r) => r.get(0),
        Err(_) => return unavailable(),
    };
    let rows = match db_query(&page_sql)
        .bind(size)
        .bind((current - 1) * size)
        .fetch_all(&pool)
        .await
    {
        Ok(r) => r,
        Err(_) => return unavailable(),
    };
    let data: Vec<Value> = rows.iter().map(|r| {
        let queue: String = r.get("queue");
        json!({"id": r.get::<String, _>("id"), "name": queue, "queue": queue, "connection": "postgres", "attempts": r.get::<i32, _>("attempts"), "exception": r.get::<String, _>("exception"), "failed_at": r.get::<i64, _>("failed_at")})
    }).collect();
    json_response(
        StatusCode::OK,
        json!({"data": data, "total": total, "current": current, "page_size": size}),
    )
}

/// Online code update is refused (upstream routes are commented out; 7Board ships via deployment).
pub(crate) async fn xboard_admin_update_refused(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = system_admin(&state, &headers).await {
        return r;
    }
    passport_fail(
        StatusCode::FORBIDDEN,
        "7Board 不支持在管理端在线更新，请通过部署流水线发布新版本",
    )
}
