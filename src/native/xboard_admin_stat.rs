//! 对照上游 V2/Admin/StatController 的九条统计接口。
//! 有意差异：没有上游 Stat/StatServer/StatUser 预计算表，直接聚合现有账本；StatUser 按秒聚合，省略无来源的 id、server_rate 等字段。
//! 内部金额始终为整数最小单位；仅 getStatRecord 的 paid_total / commission_total 在 SQL 中整除 100 输出主单位，其余接口不换算。
//! 时间窗口使用 FLOOR(EXTRACT(EPOCH FROM ...))::bigint，日桶使用数据库时区。
//! getOrder 与参考文件一致返回 code/message/data 信封；其它接口逐条保留裸数组或 success 信封。
//! 在线设备来自未过期会话，在线用户来自最近更新且启用的用户，在线节点来自有效成员租约，不冒充上游 Redis 在线状态。
//! 节点昨日排行仅累计窗口内账本；上游 getServerRank 的 whereHas 限定窗口但 withSum 未限定窗口，本项目不复制该全历史求和漏洞。
//! getStatRecord 只返回 record_at 与选中指标，不伪造预计算表的其它列；没有账本记录的日期不补零。
//! getOrder 空区间默认起止日期返回 null；上游 `date('Y-m-d', null)` 会得到 1970-01-01，不复制该 PHP 伪值。
//! 上游 `stat/getRanking` 路由指向不存在的 `StatController::getRanking`（Laravel 500）；7Board 按
//! `StatisticalService::getRanking` 的 server_traffic_rank / user_consumption_rank / invite_rank 语义实现。
//! 校验失败统一保留 passport 信封（422 + 中文文案 + data=null），上游返回 Laravel 默认 422 {message,errors}。
//! 查询参数类型错误（如 user_id=abc）同样返回 422 passport，上游 getStatUser 是 `integer` 校验失败，getOrder/getTrafficRank 同理；
//! 上游 getStatRecord 依赖 setStartAt/setEndAt，而管理端路由从未调用它们，恒返回空数组（Laravel 绑定 NULL 比较），7Board 改按可选 start_time/end_time 返回真实账本。
//! 排名 limit 默认 20，防止无界读取而钳制至 1..=100；并列时按兼容 ID 稳定排序。
//! 收入与已付日统计包含 paid/refunded（分别映射上游状态 3/4）；getStats 待佣金仅包含已完成 paid 订单。
//! getTrafficRank（上游 StatController::getTrafficRank）语义：
//!   * type 必填且只接受 node/user，未知或缺失返回 422 passport（上游 Laravel 校验失败 422）；
//!   * 当前窗口是闭区间 [start_time, end_time]（上游 `>= start` 且 `<= end`），上一窗口是
//!     [start-(end-start), start)（上游 `>= previousStart` 且 `< previousEnd`），默认窗口为
//!     最近 7 天到当前秒；结束时间不晚于开始时间时上游只返回空 data、不报错，7Board 同样返回空
//!     data（曾自行 422 拒绝，已按上游对齐）；时间戳越界仍返回 422；
//!   * 只列出当前窗口内有流量的对象（上游直接用 currentData 的 id 集合），按总流量倒序取前 10；
//!   * id 用兼容 ID 字符串（上游 `(string) $data->id`），name 为节点名/用户邮箱；
//!     change = previousValue>0 ? round((value-previous)/previous*100, 1) : 0；
//!   * 每行 timestamp 为结束时间的 ISO8601，顶层 timestamp 为当前时间（上游 date('c')），
//!     信封是裸 `{timestamp,data}`，不带 passport 的 status/message/error。
use super::*;
use axum::body::Bytes;

#[derive(Debug, Deserialize, Default)]
pub(crate) struct AdminStatQuery {
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub kind: Option<String>,
    pub r#type: Option<String>,
    pub user_id: Option<i64>,
    pub page: Option<i64>,
    #[serde(rename = "pageSize")]
    pub page_size: Option<i64>,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub limit: Option<i64>,
}
fn unavailable_stat() -> Response { passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用") }
pub(crate) fn epoch_day(s: &str) -> Option<i64> {
    if !s.is_ascii() || s.len()!=10 || s.as_bytes().get(4)!=Some(&b'-') || s.as_bytes().get(7)!=Some(&b'-') { return None; }
    let (y,m,d)=(s[0..4].parse::<i32>().ok()?,s[5..7].parse::<u32>().ok()?,s[8..10].parse::<u32>().ok()?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) { return None; }
    let leap = |year: i32| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let mdays = [31, if leap(y) { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if d == 0 || d > mdays[(m - 1) as usize] { return None; }
    let mut days = 0_i64;
    for year in 1970..y { days += if leap(year) { 366 } else { 365 }; }
    for month in 1..m { days += mdays[(month - 1) as usize] as i64; }
    Some((days + i64::from(d - 1)) * 86_400)
}
pub(crate) fn clamp(v: Option<i64>, default: i64, max: i64) -> i64 { v.unwrap_or(default).clamp(1,max) }
/// Axum 的 `Query` 拒绝（数字参数无法反序列化）与其它校验失败一样落到 422 passport，
/// 不让框架的 400 纯文本泄漏出本模块的统一错误信封。
pub(crate) type StatQuery = Result<Query<AdminStatQuery>, axum::extract::rejection::QueryRejection>;
fn stat_params(query: StatQuery) -> Option<AdminStatQuery> {
    query.ok().map(|Query(q)| q)
}
fn invalid_params() -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "查询参数格式不正确")
}
async fn admin_stat_access(headers: &HeaderMap, pool: &PgPool) -> Result<(), Response> {
    xboard_admin_access(headers,pool,"settings.manage").await.map(|_|())
}

pub(crate) async fn xboard_admin_stat_override(State(state): State<AppState>, headers: HeaderMap) -> Response {
    stat_dashboard(state,headers,true).await
}
pub(crate) async fn xboard_admin_stat_stats(State(state): State<AppState>, headers: HeaderMap) -> Response { stat_dashboard(state,headers,false).await }
async fn stat_dashboard(state: AppState, headers: HeaderMap, compact: bool) -> Response {
    let Some(pool)=&state.pool else{return unavailable_stat()}; if let Err(r)=admin_stat_access(&headers,pool).await{return r};
    let now = "FLOOR(EXTRACT(EPOCH FROM now()))::bigint";
    // SUM(bigint) 在 PostgreSQL 返回 numeric，必须显式转回 bigint，不能读取失败后伪造零。
    let sql = format!("SELECT
      (SELECT COALESCE(SUM(o.amount_minor),0)::bigint FROM orders o WHERE o.tenant_id=sevenboard_tenant_or_null() AND o.status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM o.created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM o.created_at))::bigint < {now}) AS month_income,
      (SELECT COALESCE(SUM(o.amount_minor),0)::bigint FROM orders o WHERE o.tenant_id=sevenboard_tenant_or_null() AND o.status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM o.created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM o.created_at))::bigint < {now}) AS day_income,
      (SELECT count(*) FROM users u WHERE u.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint < {now}) AS month_register_total,
      (SELECT count(*) FROM tickets t WHERE t.tenant_id=sevenboard_tenant_or_null() AND t.status=0) AS ticket_pending_total,
      (SELECT count(*) FROM orders o WHERE o.tenant_id=sevenboard_tenant_or_null() AND o.commission_status=0 AND o.invite_user_id IS NOT NULL AND o.status IN ('paid','refunded') AND o.commission_balance_minor>0) AS commission_pending_total,
      (SELECT count(*) FROM orders o WHERE o.tenant_id=sevenboard_tenant_or_null() AND o.commission_status=0 AND o.invite_user_id IS NOT NULL AND o.status='paid' AND o.commission_balance_minor>0) AS completed_commission_pending_total,
      (SELECT COALESCE(SUM(c.get_amount_minor),0)::bigint FROM commission_logs c WHERE c.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM c.created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM c.created_at))::bigint < {now}) AS commission_month_payout,
      (SELECT count(*) FROM users u WHERE u.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint < {now}) AS current_month_new_users,
      (SELECT count(*) FROM users u WHERE u.tenant_id=sevenboard_tenant_or_null()) AS total_users,
      (SELECT count(*) FROM users u WHERE u.tenant_id=sevenboard_tenant_or_null() AND (u.expires_at IS NULL OR FLOOR(EXTRACT(EPOCH FROM u.expires_at))::bigint>={now})) AS active_users,
      (SELECT count(*) FROM users u WHERE u.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM u.updated_at))::bigint>={now}-600 AND u.status>0) AS online_users,
      (SELECT COALESCE(SUM(s.online_count),0)::bigint FROM (SELECT os.user_id,count(*)::bigint AS online_count FROM online_sessions os JOIN users u ON u.id=os.user_id AND u.tenant_id=sevenboard_tenant_or_null() WHERE os.tenant_id=sevenboard_tenant_or_null() AND os.expires_at>now() GROUP BY os.user_id) s) AS online_devices,
      (SELECT count(*) FROM logical_nodes n WHERE n.tenant_id=sevenboard_tenant_or_null() AND n.enabled AND EXISTS (SELECT 1 FROM node_members m WHERE m.tenant_id=sevenboard_tenant_or_null() AND m.logical_node_id=n.id AND m.status='online' AND m.lease_expires_at>now())) AS online_nodes,
      (SELECT COALESCE(SUM(e.bytes_up),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < {now}) AS today_u,
      (SELECT COALESCE(SUM(e.bytes_down),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < {now}) AS today_d,
      (SELECT COALESCE(SUM(e.bytes_up),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < {now}) AS month_u,
      (SELECT COALESCE(SUM(e.bytes_down),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < {now}) AS month_d,
      (SELECT COALESCE(SUM(e.bytes_up),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null()) AS total_u,
      (SELECT COALESCE(SUM(e.bytes_down),0)::bigint FROM traffic_ledger_entries e WHERE e.tenant_id=sevenboard_tenant_or_null()) AS total_d");
    let Ok(row)=db_query(&sql).fetch_one(pool).await else{return unavailable_stat()};
    let i = |key| row.get::<i64,_>(key);
    let traffic = |up, down| json!({"upload":up,"download":down,"total":up+down});
    let today_traffic = traffic(i("today_u"),i("today_d"));
    let month_traffic = traffic(i("month_u"),i("month_d"));
    let total_traffic = traffic(i("total_u"),i("total_d"));
    let previous = db_query("SELECT (SELECT COALESCE(SUM(amount_minor),0)::bigint FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint) AS last_income, (SELECT COALESCE(SUM(amount_minor),0)::bigint FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '2 months'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint) AS older_income, (SELECT COALESCE(SUM(amount_minor),0)::bigint FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())-interval '1 day'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint) AS yesterday_income, (SELECT COALESCE(SUM(get_amount_minor),0)::bigint FROM commission_logs WHERE tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint) AS last_commission, (SELECT COALESCE(SUM(get_amount_minor),0)::bigint FROM commission_logs WHERE tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '2 months'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint) AS older_commission, (SELECT count(*) FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint<FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint) AS last_users").fetch_one(pool).await;
    let Ok(previous) = previous else { return unavailable_stat() };
    let p = |key| previous.get::<i64, _>(key);
    let growth = |current: i64, last: i64| if last > 0 { ((current-last) as f64 / last as f64 * 1000.0).round()/10.0 } else { 0.0 };
    let data = if compact {
        json!({"month_income":i("month_income"),"day_income":i("day_income"),"last_month_income":p("last_income"),"month_register_total":i("month_register_total"),"ticket_pending_total":i("ticket_pending_total"),"commission_pending_total":i("commission_pending_total"),"commission_month_payout":i("commission_month_payout"),"commission_last_month_payout":p("last_commission"),"online_nodes":i("online_nodes"),"online_devices":i("online_devices"),"online_users":i("online_users"),"today_traffic":today_traffic,"month_traffic":month_traffic,"total_traffic":total_traffic})
    } else {
        json!({"todayIncome":i("day_income"),"dayIncomeGrowth":growth(i("day_income"),p("yesterday_income")),"currentMonthIncome":i("month_income"),"lastMonthIncome":p("last_income"),"monthIncomeGrowth":growth(i("month_income"),p("last_income")),"lastMonthIncomeGrowth":growth(p("last_income"),p("older_income")),"currentMonthCommissionPayout":i("commission_month_payout"),"lastMonthCommissionPayout":p("last_commission"),"commissionGrowth":growth(p("last_commission"),p("older_commission")),"commissionPendingTotal":i("completed_commission_pending_total"),"currentMonthNewUsers":i("current_month_new_users"),"totalUsers":i("total_users"),"activeUsers":i("active_users"),"userGrowth":growth(i("current_month_new_users"),p("last_users")),"onlineUsers":i("online_users"),"onlineDevices":i("online_devices"),"ticketPendingTotal":i("ticket_pending_total"),"onlineNodes":i("online_nodes"),"todayTraffic":today_traffic,"monthTraffic":month_traffic,"totalTraffic":total_traffic})
    };
    Json(json!({"data":data})).into_response()
}

pub(crate) async fn xboard_admin_stat_order(State(state): State<AppState>, headers: HeaderMap, query: StatQuery) -> Response {
    let Some(q) = stat_params(query) else { return invalid_params() };
    let Some(pool)=&state.pool else{return unavailable_stat()}; if let Err(r)=admin_stat_access(&headers,pool).await{return r};
    let allowed=["paid_total","paid_count","commission_total","commission_count"];
    if let Some(k)=&q.r#type.as_ref().or(q.kind.as_ref()) && !allowed.contains(&k.as_str()) { return passport_fail(StatusCode::UNPROCESSABLE_ENTITY,"统计类型无效"); }
    let start = q.start_date.as_deref().and_then(epoch_day);
    let end = q.end_date.as_deref().and_then(epoch_day);
    if (q.start_date.is_some() && start.is_none()) || (q.end_date.is_some() && end.is_none()) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY,"日期格式不正确");
    }
    let s = start.unwrap_or(0);
    let e = end.map(|v|v+86400).unwrap_or(i64::MAX);
    let rows = db_query("WITH daily AS (SELECT date_trunc('day',paid_at) AS day,amount_minor AS paid,1::bigint AS paid_count,0::bigint AS commission,0::bigint AS commission_count FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND status IN ('paid','refunded') AND FLOOR(EXTRACT(EPOCH FROM paid_at))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM paid_at))::bigint < $2 UNION ALL SELECT date_trunc('day',created_at),0,0,get_amount_minor,1 FROM commission_logs WHERE tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM created_at))::bigint < $2) SELECT to_char(day,'YYYY-MM-DD') AS date,SUM(paid)::bigint AS paid_total,SUM(paid_count)::bigint AS paid_count,SUM(commission)::bigint AS commission_total,SUM(commission_count)::bigint AS commission_count FROM daily GROUP BY day ORDER BY day ASC").bind(s).bind(e).fetch_all(pool).await;
    let Ok(rows)=rows else{return unavailable_stat()};
    let avg = |amount:i64,count:i64| if count>0{(amount as f64/count as f64*100.0).round()/100.0}else{0.0};
    let mut totals=[0_i64;4]; let mut list=Vec::new();
    for row in &rows {
        let values=[row.get::<i64,_>("paid_total"),row.get::<i64,_>("paid_count"),row.get::<i64,_>("commission_total"),row.get::<i64,_>("commission_count")];
        for (total,value) in totals.iter_mut().zip(values) { *total+=value; }
        let date=row.get::<String,_>("date");
        if let Some(typ)=q.r#type.as_ref().or(q.kind.as_ref()) {
            let index=allowed.iter().position(|k|k==typ).unwrap();
            let label=["收款金额","收款笔数","佣金金额(已发放)","佣金笔数(已发放)"][index];
            list.push(json!({"date":date,"value":values[index],"type":label}));
        } else { list.push(json!({"date":date,"paid_total":values[0],"paid_count":values[1],"commission_total":values[2],"commission_count":values[3],"avg_order_amount":avg(values[0],values[1]),"avg_commission_amount":avg(values[2],values[3])})); }
    }
    Json(json!({"code":0,"message":"success","data":{"list":list,"summary":{"paid_total":totals[0],"paid_count":totals[1],"commission_total":totals[2],"commission_count":totals[3],"start_date":q.start_date.or_else(||rows.first().map(|r|r.get::<String,_>("date"))),"end_date":q.end_date.or_else(||rows.last().map(|r|r.get::<String,_>("date"))),"avg_paid_amount":avg(totals[0],totals[1]),"avg_commission_amount":avg(totals[2],totals[3]),"commission_rate":if totals[0]>0{(totals[2] as f64/totals[0] as f64*10000.0).round()/100.0}else{0.0}}}})).into_response()
}

pub(crate) async fn xboard_admin_stat_user(State(state): State<AppState>, headers: HeaderMap, query: StatQuery) -> Response {
    let Some(q) = stat_params(query) else { return invalid_params() };
    stat_user_impl(state,headers,q).await
}
pub(crate) async fn xboard_admin_stat_user_post(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(q) = serde_json::from_slice::<AdminStatQuery>(&body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY,"user_id 必须为整数");
    };
    stat_user_impl(state,headers,q).await
}
async fn stat_user_impl(state: AppState, headers: HeaderMap, q: AdminStatQuery) -> Response {
    let Some(pool) = &state.pool else { return unavailable_stat() };
    if let Err(r) = admin_stat_access(&headers, pool).await { return r }
    let Some(uid) = q.user_id else { return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "user_id 为必填") };
    let size = clamp(q.page_size, 10, 100);
    let off = (clamp(q.page, 1, 1_000_000)-1)*size;
    let base = "FROM traffic_ledger_entries e JOIN users u ON u.id=e.user_id AND u.tenant_id=sevenboard_tenant_or_null() WHERE e.tenant_id=sevenboard_tenant_or_null() AND u.compat_user_id=$1";
    let total = db_query(&format!("SELECT count(DISTINCT FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint) AS total {base}")).bind(uid).fetch_one(pool).await;
    let rows = db_query(&format!("SELECT FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint AS record_at,SUM(e.bytes_up)::bigint AS u,SUM(e.bytes_down)::bigint AS d {base} GROUP BY 1 ORDER BY 1 DESC LIMIT $2 OFFSET $3")).bind(uid).bind(size).bind(off).fetch_all(pool).await;
    let (Ok(total), Ok(rows)) = (total, rows) else { return unavailable_stat() };
    let data: Vec<Value> = rows.iter().map(|r| json!({"user_id":uid,"record_at":r.get::<i64,_>("record_at"),"u":r.get::<i64,_>("u"),"d":r.get::<i64,_>("d")})).collect();
    Json(json!({"data":data,"total":total.get::<i64,_>("total")})).into_response()
}

pub(crate) async fn xboard_admin_stat_server_rank(State(state): State<AppState>, headers: HeaderMap, yesterday: bool) -> Response {
    let Some(pool)=&state.pool else{return unavailable_stat()};
    if let Err(r)=admin_stat_access(&headers,pool).await{return r}
    let window = if yesterday { "FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())-interval '1 day'))::bigint AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint-1" } else { "FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= 0 AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())+interval '2 days'))::bigint-1" };
    let sql=format!("SELECT n.compat_node_id AS id,n.name,n.node_kind,SUM(e.bytes_up)::bigint AS u,SUM(e.bytes_down)::bigint AS d,SUM(e.bytes_up+e.bytes_down)::bigint AS total {STAT_NODE_FROM} WHERE e.tenant_id=sevenboard_tenant_or_null() AND {window} GROUP BY 1,2,3 ORDER BY total DESC,id");
    let Ok(rows)=db_query(&sql).fetch_all(pool).await else{return unavailable_stat()};
    passport_ok(json!(rows.iter().map(|r|json!({"server_id":r.get::<i64,_>("id"),"server_name":r.get::<String,_>("name"),"server_type":r.get::<String,_>("node_kind"),"u":r.get::<i64,_>("u"),"d":r.get::<i64,_>("d"),"total":r.get::<i64,_>("total")})).collect::<Vec<_>>()))
}
pub(crate) async fn xboard_admin_stat_last_rank(State(s):State<AppState>,h:HeaderMap)->Response{xboard_admin_stat_server_rank(State(s),h,false).await}
pub(crate) async fn xboard_admin_stat_yesterday_rank(State(s):State<AppState>,h:HeaderMap)->Response{xboard_admin_stat_server_rank(State(s),h,true).await}

const STAT_NODE_FROM: &str = "FROM traffic_ledger_entries e JOIN traffic_batches b ON b.id=e.batch_id AND b.tenant_id=sevenboard_tenant_or_null() JOIN node_members m ON m.id=b.node_member_id AND m.tenant_id=sevenboard_tenant_or_null() JOIN logical_nodes n ON n.id=m.logical_node_id AND n.tenant_id=sevenboard_tenant_or_null()";
const STAT_USER_FROM: &str = "FROM traffic_ledger_entries e JOIN users u ON u.id=e.user_id AND u.tenant_id=sevenboard_tenant_or_null()";

pub(crate) async fn xboard_admin_stat_ranking(State(state): State<AppState>, headers: HeaderMap, query: StatQuery) -> Response {
    let Some(q) = stat_params(query) else { return invalid_params() };
    let Some(pool) = &state.pool else { return unavailable_stat() };
    if let Err(r) = admin_stat_access(&headers, pool).await { return r }
    let typ = q.r#type.as_deref().unwrap_or("");
    let sql = match typ {
        "server_traffic_rank" => format!("SELECT n.compat_node_id AS id,n.node_kind AS name,SUM(e.bytes_up)::bigint AS u,SUM(e.bytes_down)::bigint AS d,SUM(e.bytes_up+e.bytes_down)::bigint AS total {STAT_NODE_FROM} WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < $2 GROUP BY 1,2 ORDER BY total DESC,id LIMIT $3"),
        "user_consumption_rank" => format!("SELECT u.compat_user_id AS id,u.email AS name,SUM(e.bytes_up)::bigint AS u,SUM(e.bytes_down)::bigint AS d,SUM(e.bytes_up+e.bytes_down)::bigint AS total {STAT_USER_FROM} WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < $2 GROUP BY 1,2 ORDER BY total DESC,id LIMIT $3"),
        "invite_rank" => "SELECT parent.compat_user_id AS id,parent.email AS name,count(*)::bigint AS total FROM users child JOIN users parent ON parent.id=child.invite_user_id AND parent.tenant_id=sevenboard_tenant_or_null() WHERE child.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM child.created_at))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM child.created_at))::bigint < $2 GROUP BY 1,2 ORDER BY total DESC,id LIMIT $3".to_owned(),
        _ => return passport_ok(Value::Null),
    };
    let Ok(rows) = db_query(&sql).bind(q.start_time.unwrap_or(0)).bind(q.end_time.unwrap_or(unix_now())).bind(clamp(q.limit,20,100)).fetch_all(pool).await else { return unavailable_stat() };
    passport_ok(json!(rows.iter().map(|r| {
        let id=r.get::<i64,_>("id"); let name=r.get::<String,_>("name"); let total=r.get::<i64,_>("total");
        match typ {
            "invite_rank" => json!({"invite_user_id":id,"email":name,"count":total}),
            "user_consumption_rank" => json!({"user_id":id,"email":name,"u":r.get::<i64,_>("u"),"d":r.get::<i64,_>("d"),"total":total}),
            _ => json!({"server_id":id,"server_type":name,"u":r.get::<i64,_>("u"),"d":r.get::<i64,_>("d"),"total":total}),
        }
    }).collect::<Vec<_>>()))
}
pub(crate) async fn xboard_admin_stat_record(State(state): State<AppState>, headers: HeaderMap, query: StatQuery) -> Response {
    let Some(q) = stat_params(query) else { return invalid_params() };
    let Some(pool) = &state.pool else { return unavailable_stat() };
    if let Err(r) = admin_stat_access(&headers, pool).await { return r }
    let (table, time, aggregate, filter) = match q.r#type.as_deref() {
        Some("paid_total") => ("orders", "paid_at", "COALESCE(SUM(amount_minor),0)::bigint / 100", "AND status IN ('paid','refunded')"),
        Some("commission_total") => ("commission_logs", "created_at", "COALESCE(SUM(get_amount_minor),0)::bigint / 100", ""),
        Some("register_count") => ("users", "created_at", "count(*)", ""),
        _ => return Json(json!({"data":null})).into_response(),
    };
    let sql = format!("SELECT FLOOR(EXTRACT(EPOCH FROM date_trunc('day',{time})))::bigint AS record_at, {aggregate} AS value FROM {table} WHERE tenant_id=sevenboard_tenant_or_null() {filter} AND FLOOR(EXTRACT(EPOCH FROM date_trunc('day',{time})))::bigint >= $1 AND FLOOR(EXTRACT(EPOCH FROM date_trunc('day',{time})))::bigint < $2 GROUP BY 1 ORDER BY 1 ASC");
    let Ok(rows) = db_query(&sql).bind(q.start_time.unwrap_or(0)).bind(q.end_time.unwrap_or(i64::MAX)).fetch_all(pool).await else { return unavailable_stat() };
    let typ = q.r#type.as_deref().unwrap();
    let data: Vec<Value> = rows.iter().map(|r| json!({"record_at":r.get::<i64,_>("record_at"),typ:r.get::<i64,_>("value")})).collect();
    Json(json!({"data":data})).into_response()
}
pub(crate) async fn xboard_admin_stat_traffic_rank(State(state): State<AppState>, headers: HeaderMap, query: StatQuery) -> Response {
    let Some(q) = stat_params(query) else { return invalid_params() };
    let Some(pool) = &state.pool else { return unavailable_stat() };
    if let Err(r) = admin_stat_access(&headers, pool).await { return r }
    let (id, name, from) = match q.r#type.as_deref() {
        Some("user") => ("u.compat_user_id", "u.email", STAT_USER_FROM),
        Some("node") => ("n.compat_node_id", "n.name", STAT_NODE_FROM),
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY,"排行类型无效"),
    };
    let now = unix_now();
    let end = q.end_time.unwrap_or(now);
    let start = q.start_time.unwrap_or(now-7*86400);
    if !(1_000_000_000..=9_999_999_999).contains(&start) || !(1_000_000_000..=9_999_999_999).contains(&end) { return passport_fail(StatusCode::UNPROCESSABLE_ENTITY,"时间范围无效") }
    let sql = format!("SELECT {id} AS id,{name} AS name,COALESCE(SUM(e.bytes_up+e.bytes_down) FILTER(WHERE FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= $1),0)::bigint AS value,COALESCE(SUM(e.bytes_up+e.bytes_down) FILTER(WHERE FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint < $1),0)::bigint AS previous {from} WHERE e.tenant_id=sevenboard_tenant_or_null() AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= $3 AND FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint <= $2 GROUP BY 1,2 HAVING count(*) FILTER(WHERE FLOOR(EXTRACT(EPOCH FROM e.recorded_at))::bigint >= $1)>0 ORDER BY value DESC,id LIMIT 10");
    let Ok(rows) = db_query(&sql).bind(start).bind(end).bind(start-(end-start)).fetch_all(pool).await else { return unavailable_stat() };
    let Ok(stamp) = db_query("SELECT to_char(to_timestamp($1)::timestamptz,'YYYY-MM-DD\"T\"HH24:MI:SSTZH:TZM') AS stamp,to_char(now(),'YYYY-MM-DD\"T\"HH24:MI:SSTZH:TZM') AS current").bind(end as f64).fetch_one(pool).await else { return unavailable_stat() };
    let data: Vec<Value> = rows.iter().map(|r| {
        let value=r.get::<i64,_>("value"); let previous=r.get::<i64,_>("previous");
        json!({"id":r.get::<i64,_>("id").to_string(),"name":r.get::<String,_>("name"),"value":value,"previousValue":previous,"change":if previous>0{((value-previous) as f64/previous as f64*1000.0).round()/10.0}else{0.0},"timestamp":stamp.get::<String,_>("stamp")})
    }).collect();
    Json(json!({"timestamp":stamp.get::<String,_>("current"),"data":data})).into_response()
}
