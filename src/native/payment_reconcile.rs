//! Tenant-bound reconciliation scheduling and administrative entry points.
use super::payments::{reconcile, resolve_secret_ref};
use super::*;
use axum::body::Bytes;

#[derive(Clone, Copy)]
pub(super) struct Config {
    pub(super) enabled: bool,
    pub(super) interval: Duration,
    min_minutes: i32,
    max_days: i32,
    batch_size: i64,
    pub(super) timeout: Duration,
}

impl Config {
    pub(super) fn from_env() -> Self {
        Self::parse(|key| env::var(format!("SEVENBOARD_PAYMENT_RECONCILE_{key}")).ok())
    }
    pub(super) fn parse(get: impl Fn(&str) -> Option<String>) -> Self {
        let number = |key, default, max| {
            get(key)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(default)
                .clamp(1, max)
        };
        Self {
            enabled: get("ENABLED").is_none_or(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "true" | "on" | "yes" | "1"
                )
            }),
            interval: Duration::from_secs(u64::from(number("INTERVAL_SECONDS", 300, 86400))),
            min_minutes: number("MIN_AGE_MINUTES", 10, 525600) as i32,
            max_days: number("MAX_AGE_DAYS", 3, 365) as i32,
            batch_size: i64::from(number("BATCH_SIZE", 25, 200)),
            timeout: Duration::from_secs(u64::from(number("TIMEOUT_SECONDS", 5, 60))),
        }
    }
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/order/reconcile", post(one))
        .route("/order/reconcileBatch", post(batch))
        .route("/order/reconcileManual", get(manual))
}

const CANDIDATES: &str = "SELECT o.id,o.trade_no FROM orders AS o
 LEFT JOIN payment_reconcile_checks AS c ON (c.tenant_id,c.order_id)=(o.tenant_id,o.id)
 WHERE o.tenant_id=sevenboard_tenant_or_null() AND o.status IN ('pending','cancelled')
 AND o.created_at < now()-make_interval(mins => $1) AND o.created_at >= now()-make_interval(days => $2)
 AND EXISTS (SELECT 1 FROM payment_attempts AS a WHERE (a.tenant_id,a.order_id)=(o.tenant_id,o.id))";

async fn record(pool: &PgPool, trade_no: &str, result: &str) -> Result<(), SqlxError> {
    db_query("INSERT INTO payment_reconcile_checks(tenant_id,order_id,result)
        SELECT tenant_id,id,$2 FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1
        ON CONFLICT (tenant_id,order_id) DO UPDATE SET checked_at=now(),result=excluded.result")
        .bind(trade_no).bind(result).execute(pool).await?;
    Ok(())
}

async fn check(pool: &PgPool, trade: String, admin: Option<i64>, cfg: Config) -> Value {
    let result =
        match reconcile::reconcile_order(pool, &trade, admin, &resolve_secret_ref, cfg.timeout)
            .await
        {
            Ok(r) => r.outcome,
            Err(e) => e.code(),
        };
    let recorded = record(pool, &trade, result).await.is_ok();
    if !recorded {
        eprintln!("payment reconcile: result persistence failed");
    }
    json!({"trade_no":trade,"result":result,"result_recorded":recorded})
}

async fn run_batch(
    pool: &PgPool,
    admin: Option<i64>,
    cfg: Config,
) -> Result<Vec<Value>, SqlxError> {
    // A manual batch walks the complete selection in key order; scheduled batches rotate by
    // last observation, so unpaid/unsupported orders cannot monopolise the first page.
    let order_by = if admin.is_some() {
        " AND ($3::uuid IS NULL OR o.id>$3) ORDER BY o.id LIMIT $4"
    } else {
        " AND $3::uuid IS NULL ORDER BY c.checked_at NULLS FIRST,o.created_at,o.id LIMIT $4"
    };
    let sql = format!("{CANDIDATES}{order_by}");
    let mut out = Vec::new();
    let mut after: Option<Uuid> = None;
    loop {
        let rows = db_query(&sql)
            .bind(cfg.min_minutes)
            .bind(cfg.max_days)
            .bind(after)
            .bind(cfg.batch_size)
            .fetch_all(pool)
            .await?;
        let full = rows.len() as i64 == cfg.batch_size;
        let mut trades = Vec::with_capacity(rows.len());
        for row in rows {
            after = Some(row.try_get("id")?);
            trades.push(row.try_get::<String, _>("trade_no")?);
        }
        let mut checks = futures_util::stream::iter(
            trades
                .into_iter()
                .map(|trade| check(pool, trade, admin, cfg)),
        )
        .buffer_unordered(4);
        while let Some(result) = checks.next().await {
            out.push(result);
        }
        if admin.is_none() || !full {
            break;
        }
    }
    Ok(out)
}

pub(super) fn start(pool: Option<PgPool>, cfg: Config) -> Option<tokio::task::JoinHandle<()>> {
    let pool = pool.filter(|_| cfg.enabled)?;
    Some(tokio::spawn(async move {
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + cfg.interval, cfg.interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            if pool.is_closed() {
                break;
            }
            if run_batch(&pool, None, cfg).await.is_err() {
                eprintln!("payment reconcile: batch selection failed");
            }
        }
    }))
}

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

async fn trigger(
    pool: &PgPool,
    admin: i64,
    kind: &str,
    trade: Option<&str>,
) -> Result<(), SqlxError> {
    db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) VALUES(sevenboard_tenant_or_null(),$1,'payment.reconcile.request','payment',$2,'success',$3)")
        .bind(admin).bind(trade.unwrap_or("batch")).bind(json!({"source":"reconcile","operation":kind})).execute(pool).await?;
    Ok(())
}

async fn one(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let (pool, admin) = match xboard_admin_orders::order_admin(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(e) => return e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let trade = field(&map, "trade_no");
    if trade.is_empty() || trade.len() > 128 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订单号有误");
    }
    if trigger(&pool, admin, "one", Some(&trade)).await.is_err() {
        return unavailable();
    }
    passport_ok(check(&pool, trade, Some(admin), Config::from_env()).await)
}
async fn batch(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (pool, admin) = match xboard_admin_orders::order_admin(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(e) => return e,
    };
    if trigger(&pool, admin, "batch", None).await.is_err() {
        return unavailable();
    }
    match run_batch(&pool, Some(admin), Config::from_env()).await {
        Ok(rows) => passport_ok(json!(rows)),
        Err(_) => unavailable(),
    }
}
#[derive(Deserialize)]
struct Page {
    limit: Option<i64>,
    offset: Option<i64>,
}
async fn manual(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Response {
    let (pool, _) = match xboard_admin_orders::order_admin(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(e) => return e,
    };
    match reconcile::list_manual_reviews(
        &pool,
        page.limit.unwrap_or(50).clamp(1, 200),
        page.offset.unwrap_or(0).max(0),
    )
    .await
    {
        Ok(rows) => passport_ok(rows),
        Err(_) => unavailable(),
    }
}
