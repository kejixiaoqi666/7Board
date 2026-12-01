//! 节点复制对照上游 V2/Admin/Server/ManageController.php::copy：隐藏副本、生成新 ID、清空流量。
//! 有意差异：上游保留名称，本实现为租户内唯一名称追加新 UUID；无 code 列，兼容 ID 重新生成。
//! 仅复制静态策略、协议、组/路由/用户授权绑定、机器及父节点引用；不复制成员、证书、流量或运行态版本。
//! 有意差异：用户读取链路尚不检查 show，副本同时 enabled=false，防止复制后立即对用户可见。
//! 内嵌敏感字段直接移除而非复制脱敏占位值，secret_ref 指针保留；复制及审计在同一事务中。
//! 批量操作对照 ManageController::{sort,batchDelete,batchUpdate,resetTraffic,batchResetTraffic}。
//! 有意差异：缺失或跨租户目标整批拒绝，逐目标事务审计；sort 仅支持非负 i32。
//! 删除不绕过不可变批次的外键；重置仅写 0017 基线，不影响计费账本和幂等性。
//! MachineController::history 映射 0017 采样字段，保留 bigint 字节精度，时间向下取整。
//! 节点汇总展示扣除基线，成员诊断仍展示原始累计字节；历史接口独立于 fetch，与上游路由一致。
//! 兼容错误沿用现有 passport envelope；未增加上游 400202 数字业务码。
//! ManageController 的 getNodes/save/update/drop 与 generateEchKey，以及 MachineController 的 nodes
//! 已在本模块实现。ECH 私钥仅在认证后的管理员响应里一次性返回（与上游一致），不写日志/审计/数据库，审计只记 `public_name`；
//! 原 `env:` 引用已删除，因为它无法让运维取得生成的私钥，导致 ECH 密钥实际不可用。
//! 机器删除在存在节点成员/节点关联时先在同一事务解除关联，避免 0017 的 RESTRICT 外键留下半完成状态。
//! 节点 drop/copy 原先走 require_admin_permission（401 `{"error":...}`），与同族 server/manage/* 不一致；
//! 现统一为 owner 门禁 + passport 信封（上游 admin 中间件 403 data=null），drop 缺参/非整数按上游
//! `required|integer` 回 422。有意差异：0017 的 node_traffic_reset_baselines 对 logical_nodes 是
//! ON DELETE RESTRICT，而上游无此表，drop 在同一事务内先删该节点基线再删节点，否则重置过流量的节点
//! 永远删不掉；失败仍按上游 500「删除失败」整事务回滚。
use super::*;

fn fabric_integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn fabric_boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        _ => match fabric_integer(value)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
    }
}

#[derive(Clone, Copy)]
enum NodeBatchAction {
    Sort,
    Delete,
    Update,
    Reset,
    BatchReset,
}

impl NodeBatchAction {
    fn audit(self) -> &'static str {
        match self {
            Self::Sort => "node.sort",
            Self::Delete => "node.batch_delete",
            Self::Update => "node.batch_update",
            Self::Reset => "node.reset_traffic",
            Self::BatchReset => "node.batch_reset_traffic",
        }
    }
    fn failure(self) -> &'static str {
        match self {
            Self::Sort => "保存失败",
            Self::Delete => "批量删除失败",
            Self::Update => "批量更新失败",
            Self::Reset => "重置失败",
            Self::BatchReset => "批量重置失败",
        }
    }
}

async fn xboard_node_batch(
    state: AppState,
    headers: HeaderMap,
    body: axum::body::Bytes,
    action: NodeBatchAction,
) -> Response {
    // 与同族 server/manage/* 一致：owner 门禁 + passport 信封（上游 admin 中间件 403 data=null），
    // 不再用 require_admin_permission 的 401 `{"error":...}` 形状。
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let payload = if matches!(action, NodeBatchAction::Sort) && body.len() <= 1024 * 1024 {
        serde_json::from_slice::<Value>(&body).ok()
    } else {
        parse_body(&headers, &body).map(Value::Object)
    };
    let Some(payload) = payload else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let mut targets = Vec::new();
    match action {
        NodeBatchAction::Sort => {
            let Some(items) = payload.as_array() else {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            };
            for item in items {
                for key in ["id", "order"] {
                    if item.get(key).is_some_and(|v| fabric_integer(v).is_none()) {
                        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
                    }
                }
                if let (Some(id), Some(order)) = (item.get("id"), item.get("order")) {
                    let id = fabric_integer(id).unwrap();
                    let Some(order) = fabric_integer(order)
                        .and_then(|v| i32::try_from(v).ok())
                        .filter(|v| *v >= 0)
                    else {
                        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
                    };
                    targets.push((id, Some(order)));
                }
            }
        }
        NodeBatchAction::Reset => {
            let Some(id) = payload.get("id").and_then(fabric_integer) else {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            };
            targets.push((id, None));
        }
        _ => {
            let Some(ids) = payload.get("ids").and_then(Value::as_array) else {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            };
            // 上游 `ids: required|array` 对空数组同样判 required 失败 → 422（后续
            // `empty($ids)` 的 400 分支实际不可达），这里按上游的 422 回。
            if ids.is_empty() {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            }
            let mut seen = HashSet::new();
            for value in ids {
                let Some(id) = fabric_integer(value) else {
                    return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
                };
                if seen.insert(id) {
                    targets.push((id, None));
                }
            }
        }
    }
    let mut show = None;
    let mut enabled = None;
    let mut machine = None;
    if matches!(action, NodeBatchAction::Update) {
        if let Some(value) = payload.get("show").filter(|v| !v.is_null()) {
            show = fabric_integer(value)
                .filter(|v| matches!(v, 0 | 1))
                .map(|v| v == 1);
            if show.is_none() {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            }
        }
        if let Some(value) = payload.get("enabled").filter(|v| !v.is_null()) {
            enabled = fabric_boolean(value);
            if enabled.is_none() {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
            }
        }
        if let Some(value) = payload.get("machine_id") {
            machine = Some(if value.is_null() {
                0
            } else {
                let Some(id) = fabric_integer(value) else {
                    return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
                };
                id
            });
        }
        if show.is_none() && enabled.is_none() && machine.is_none() {
            return passport_fail(StatusCode::BAD_REQUEST, "没有可更新的字段");
        }
    }
    let result = async {
        let mut tx = pool.begin().await.map_err(|_| "write_failed")?;
        let machine_id = if let Some(id) = machine.filter(|id| *id != 0) {
            Some(db_query("SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 FOR SHARE")
                .bind(id).fetch_optional(&mut *tx).await.map_err(|_| "write_failed")?.ok_or("machine_not_found")?.get::<Uuid,_>("id"))
        } else { None };
        let ids: Vec<i64> = targets.iter().map(|(id, _)| *id).collect();
        let rows = db_query("SELECT id,compat_node_id FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND compat_node_id = ANY($1) ORDER BY id FOR UPDATE")
            .bind(&ids).fetch_all(&mut *tx).await.map_err(|_| "write_failed")?;
        if ids.iter().any(|id| !rows.iter().any(|r| r.get::<i64,_>("compat_node_id") == *id)) { return Err("logical_node_not_found"); }
        for (compat, order) in &targets {
            let id = rows.iter().find(|r| r.get::<i64,_>("compat_node_id") == *compat).unwrap().get::<Uuid,_>("id");
            match action {
                NodeBatchAction::Sort => {
                    db_query("UPDATE logical_nodes SET sort = $1, updated_at = now() WHERE tenant_id = sevenboard_tenant_or_null() AND id = $2")
                        .bind(order).bind(id).execute(&mut *tx).await.map_err(|_| "write_failed")?;
                }
                NodeBatchAction::Update => {
                    db_query("UPDATE logical_nodes SET show = COALESCE($1,show), enabled = COALESCE($2,enabled), machine_id = CASE WHEN $3 THEN $4 ELSE machine_id END, desired_revision = desired_revision + 1, updated_at = now() WHERE tenant_id = sevenboard_tenant_or_null() AND id = $5")
                        .bind(show).bind(enabled).bind(machine.is_some()).bind(machine_id).bind(id).execute(&mut *tx).await.map_err(|_| "write_failed")?;
                }
                NodeBatchAction::Delete => {
                    db_query("DELETE FROM node_traffic_reset_baselines WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1")
                        .bind(id).execute(&mut *tx).await.map_err(|_| "write_failed")?;
                    db_query("DELETE FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1")
                        .bind(id).execute(&mut *tx).await.map_err(|_| "write_failed")?;
                }
                NodeBatchAction::Reset | NodeBatchAction::BatchReset => {
                    db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id,baseline_up_bytes,baseline_down_bytes) SELECT sevenboard_tenant_or_null(),n.id,COALESCE(SUM(b.total_up),0)::bigint,COALESCE(SUM(b.total_down),0)::bigint FROM logical_nodes n LEFT JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id LEFT JOIN traffic_batches b ON b.tenant_id = sevenboard_tenant_or_null() AND b.node_member_id = m.id WHERE n.tenant_id = sevenboard_tenant_or_null() AND n.id = $1 GROUP BY n.id ON CONFLICT(tenant_id,logical_node_id) DO UPDATE SET baseline_up_bytes = EXCLUDED.baseline_up_bytes, baseline_down_bytes = EXCLUDED.baseline_down_bytes, reset_at = now() WHERE node_traffic_reset_baselines.tenant_id = sevenboard_tenant_or_null()")
                        .bind(id).execute(&mut *tx).await.map_err(|_| "write_failed")?;
                }
            }
            fabric_audit(&mut tx,admin,action.audit(),"logical_node",id,json!({"compat_node_id":compat,"order":order,"show":show,"enabled":enabled,"machine_id":machine}))
                .await.map_err(|_| "write_failed")?;
        }
        tx.commit().await.map_err(|_| "write_failed")
    }.await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err("logical_node_not_found") => passport_fail(StatusCode::BAD_REQUEST, "服务器不存在"),
        Err("machine_not_found") => passport_fail(StatusCode::BAD_REQUEST, "机器不存在"),
        Err(_) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, action.failure()),
    }
}

pub(crate) async fn xboard_admin_node_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    xboard_node_batch(state, headers, body, NodeBatchAction::Sort).await
}
pub(crate) async fn xboard_admin_node_batch_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    xboard_node_batch(state, headers, body, NodeBatchAction::Delete).await
}
pub(crate) async fn xboard_admin_node_batch_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    xboard_node_batch(state, headers, body, NodeBatchAction::Update).await
}
pub(crate) async fn xboard_admin_node_reset_traffic(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    xboard_node_batch(state, headers, body, NodeBatchAction::Reset).await
}
pub(crate) async fn xboard_admin_node_batch_reset_traffic(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    xboard_node_batch(state, headers, body, NodeBatchAction::BatchReset).await
}

#[derive(Debug, Deserialize)]
pub(crate) struct MachineHistoryQuery {
    pub(crate) machine_id: i64,
    pub(crate) limit: Option<i64>,
    pub(crate) range_hours: Option<i64>,
}

pub(crate) async fn xboard_admin_machine_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<MachineHistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    // 上游 admin 中间件对未授权请求回 403；本模块其余管理路由也走 owner 门禁 + passport envelope，
    // 历史接口原先用 require_admin（401 + `{"error":...}`）与同族不一致，这里统一。
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    // 上游 `validate([...])` 对缺失/非法的 machine_id、limit、range_hours 一律 422（不是 axum 的 400）。
    let Ok(Query(query)) = query else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    if query.limit.is_some_and(|v| !(10..=1440).contains(&v))
        || query.range_hours.is_some_and(|v| !(1..=24).contains(&v))
    {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    }
    let result = async {
        let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
        let machine = db_query("SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 FOR SHARE")
            .bind(query.machine_id).fetch_optional(&mut *tx).await.map_err(|_| "database_unavailable")?.ok_or("machine_not_found")?.get::<Uuid,_>("id");
        let rows = db_query("SELECT cpu_usage_percent AS cpu,memory_total_bytes AS mem_total,memory_used_bytes AS mem_used,disk_total_bytes AS disk_total,disk_used_bytes AS disk_used,download_bytes_per_second AS net_in_speed,upload_bytes_per_second AS net_out_speed,FLOOR(EXTRACT(EPOCH FROM sampled_at))::bigint AS recorded_at FROM machine_load_samples WHERE tenant_id = sevenboard_tenant_or_null() AND machine_id = $1 AND ($2::bigint IS NULL OR FLOOR(EXTRACT(EPOCH FROM sampled_at))::bigint >= FLOOR(EXTRACT(EPOCH FROM now()))::bigint - $2 * 3600) ORDER BY sampled_at DESC,id DESC LIMIT $3")
            .bind(machine).bind(query.range_hours).bind(query.limit.unwrap_or(60)).fetch_all(&mut *tx).await.map_err(|_| "database_unavailable")?;
        let history = rows.iter().rev().map(|r| json!({"cpu":r.get::<f64,_>("cpu"),"mem_total":r.get::<i64,_>("mem_total"),"mem_used":r.get::<i64,_>("mem_used"),"disk_total":r.get::<i64,_>("disk_total"),"disk_used":r.get::<i64,_>("disk_used"),"net_in_speed":r.get::<i64,_>("net_in_speed"),"net_out_speed":r.get::<i64,_>("net_out_speed"),"recorded_at":r.get::<i64,_>("recorded_at")})).collect::<Vec<_>>();
        tx.commit().await.map_err(|_| "database_unavailable")?;
        Ok(history)
    }.await;
    match result {
        Ok(history) => passport_ok(json!(history)),
        Err("machine_not_found") => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

fn node_copy_config(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(node_copy_config).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, value)| {
                    !protocols::masks_value(key, value)
                        && !protocols::masks_blob(value)
                        && !matches!(key.to_ascii_lowercase().as_str(), "key" | "key_path")
                })
                .map(|(key, value)| (key.clone(), node_copy_config(value)))
                .collect(),
        ),
        value if protocols::masks_blob(value) => Value::Null,
        _ => value.clone(),
    }
}

#[cfg(test)]
mod node_copy_tests {
    use super::*;

    #[test]
    fn node_batch_scalar_validation_matches_integer_and_boolean_fields() {
        assert_eq!(fabric_integer(&json!("42")), Some(42));
        assert_eq!(fabric_integer(&json!(false)), None);
        assert_eq!(fabric_integer(&json!(1.5)), None);
        for value in [json!(true), json!(1), json!("1")] {
            assert_eq!(fabric_boolean(&value), Some(true));
        }
        for value in [json!(false), json!(0), json!("0")] {
            assert_eq!(fabric_boolean(&value), Some(false));
        }
        for value in [json!(2), json!("true"), Value::Null] {
            assert_eq!(fabric_boolean(&value), None);
        }
    }

    #[test]
    fn node_copy_config_removes_nested_secrets() {
        let source = json!({
            "token": "模拟值",
            "tls": {"private_key": "模拟值", "secret_ref": "env:TEST", "server_name": "example.invalid"},
            "ech": {"key": "模拟值", "key_path": "/模拟路径", "config": "公开配置"},
            "items": [{"password": "模拟值", "port": 443}, "-----BEGIN PRIVATE KEY-----模拟值"],
            "decryption": "none"
        });
        assert_eq!(
            node_copy_config(&source),
            json!({
                "tls": {"secret_ref": "env:TEST", "server_name": "example.invalid"},
                "ech": {"config": "公开配置"},
                "items": [{"port": 443}, null],
                "decryption": "none"
            })
        );
        assert!(source.get("token").is_some());
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct NodeCopyRequest {
    pub(crate) id: Uuid,
}

pub(crate) async fn copy_node_row(
    pool: &PgPool,
    admin_id: i64,
    source_id: Option<Uuid>,
    compat_id: Option<i64>,
) -> Result<Value, &'static str> {
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let source = db_query(
        "SELECT id, name, node_kind, enabled, protocol_policy, route_policy, machine_id, parent_id, sort \
         FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() \
         AND (($1::uuid IS NOT NULL AND id = $1) OR ($2::bigint IS NOT NULL AND compat_node_id = $2)) FOR UPDATE",
    ).bind(source_id).bind(compat_id).fetch_optional(&mut *tx).await
        .map_err(|_| "database_unavailable")?.ok_or("logical_node_not_found")?;
    let source_id: Uuid = source.try_get("id").map_err(|_| "database_row_invalid")?;
    let id = Uuid::new_v4();
    let source_name: String = source.try_get("name").map_err(|_| "database_row_invalid")?;
    let suffix = format!("（副本 {id}）");
    let mut name = source_name;
    while name.len() + suffix.len() > 160 {
        name.pop();
    }
    name.push_str(&suffix);
    let policy: Value = source
        .try_get("protocol_policy")
        .map_err(|_| "database_row_invalid")?;
    let routes: Value = source
        .try_get("route_policy")
        .map_err(|_| "database_row_invalid")?;
    let inserted = db_query(
        "INSERT INTO logical_nodes (tenant_id,id,name,node_kind,enabled,protocol_policy,route_policy,machine_id,parent_id,show,sort) \
         SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,$6,$7,$8,false,$9 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL AND NOT EXISTS \
         (SELECT 1 FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND name = $2) RETURNING compat_node_id",
    ).bind(id).bind(&name).bind(source.get::<String,_>("node_kind"))
        .bind(false).bind(node_copy_config(&policy)).bind(node_copy_config(&routes))
        .bind(source.get::<Option<Uuid>,_>("machine_id")).bind(source.get::<Option<Uuid>,_>("parent_id"))
        .bind(source.get::<i32,_>("sort")).fetch_optional(&mut *tx).await
        .map_err(|_| "node_copy_rejected")?.ok_or("node_copy_rejected")?;
    let protocols = db_query("SELECT protocol,enabled,config FROM node_protocols WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1 ORDER BY protocol")
        .bind(source_id).fetch_all(&mut *tx).await.map_err(|_| "database_unavailable")?;
    for protocol in &protocols {
        db_query("INSERT INTO node_protocols(tenant_id,id,logical_node_id,protocol,enabled,config) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5 WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(Uuid::new_v4()).bind(id).bind(protocol.get::<String,_>("protocol"))
            .bind(protocol.get::<bool,_>("enabled")).bind(node_copy_config(&protocol.get::<Value,_>("config")))
            .execute(&mut *tx).await.map_err(|_| "node_copy_rejected")?;
    }
    for sql in [
        "INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) SELECT tenant_id,group_id,$1 FROM node_group_memberships WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $2",
        "INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id,sort) SELECT tenant_id,$1,route_id,sort FROM node_route_bindings WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $2",
        "INSERT INTO node_user_bindings(tenant_id,logical_node_id,user_id,enabled) SELECT tenant_id,$1,user_id,enabled FROM node_user_bindings WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $2",
    ] {
        db_query(sql)
            .bind(id)
            .bind(source_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| "node_copy_rejected")?;
    }
    db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,'node.copy','logical_node',$2,'success',$3 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(admin_id).bind(id.to_string()).bind(json!({"source_id":source_id,"protocols_copied":protocols.len()}))
        .execute(&mut *tx).await.map_err(|_| "audit_write_failed")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(
        json!({"id":id,"compat_node_id":inserted.get::<i64,_>("compat_node_id"),"name":name,"show":false}),
    )
}

pub(crate) async fn copy_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeCopyRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin = match require_admin_permission(&headers, pool, "owner").await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    match copy_node_row(pool, admin, Some(payload.id), None).await {
        Ok(value) => json_response(StatusCode::CREATED, value),
        Err("logical_node_not_found") => {
            error_response(StatusCode::NOT_FOUND, "logical_node_not_found")
        }
        Err(error) => error_response(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

pub(crate) async fn xboard_admin_node_copy(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(payload) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let id = payload
        .get("id")
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()));
    let Some(id) = id.filter(|id| *id > 0) else {
        return passport_fail(StatusCode::BAD_REQUEST, "服务器不存在");
    };
    match copy_node_row(&pool, admin, None, Some(id)).await {
        Ok(_) => passport_ok(json!(true)),
        Err("logical_node_not_found") => passport_fail(StatusCode::BAD_REQUEST, "服务器不存在"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

#[derive(Debug, Deserialize)]
struct HeartbeatSessionRequest {
    connection_id: String,
    user_id: Uuid,
    #[serde(default)]
    bytes_up: u64,
    #[serde(default)]
    bytes_down: u64,
    #[serde(default)]
    metadata: Value,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NodeHeartbeatRequest {
    logical_id: Uuid,
    #[serde(default)]
    member_id: Option<Uuid>,
    member_key: String,
    #[serde(default)]
    display_name: String,
    endpoint_host: String,
    endpoint_port: u16,
    #[serde(default = "default_true")]
    ready: bool,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    connections: u32,
    #[serde(default)]
    online_user_count: u32,
    #[serde(default)]
    cpu_millis: u16,
    #[serde(default)]
    memory_millis: u16,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default = "default_capacity_connections")]
    capacity_connections: u32,
    #[serde(default)]
    sessions: Vec<HeartbeatSessionRequest>,
}

fn default_true() -> bool {
    true
}

fn default_capacity_connections() -> u32 {
    1_000
}

pub(crate) fn redact_config_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(redact_config_value).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    let redacted =
                        if protocols::masks_value(key, value) || protocols::masks_blob(value) {
                            Value::String("[REDACTED]".to_owned())
                        } else {
                            redact_config_value(value)
                        };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn load_score(connections: u32, capacity: u32, cpu_millis: u16, memory_millis: u16) -> f64 {
    let connection_ratio = (connections as f64 / capacity.max(1) as f64).clamp(0.0, 2.0) / 2.0;
    let cpu = cpu_millis as f64 / 1_000.0;
    let memory = memory_millis as f64 / 1_000.0;
    (0.45 * connection_ratio + 0.35 * cpu + 0.20 * memory).clamp(0.0, 1.0)
}

pub(crate) async fn runtime_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeHeartbeatRequest>,
) -> Response {
    if !node_report_key_valid(&headers) {
        return error_response(StatusCode::UNAUTHORIZED, "node_report_unauthorized");
    }
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if !bounded_text(&payload.member_key, 160)
        || !bounded_text(&payload.endpoint_host, 255)
        || (!payload.display_name.is_empty() && !bounded_text(&payload.display_name, 160))
        || payload.endpoint_port == 0
        || payload.cpu_millis > 1_000
        || payload.memory_millis > 1_000
        || payload
            .last_error
            .as_deref()
            .is_some_and(|error| !bounded_text(error, 256))
        || payload.capacity_connections == 0
        || payload.connections > 2_000_000
        || payload.sessions.len() > 16_384
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_node_heartbeat");
    }
    let mut connection_ids = HashSet::with_capacity(payload.sessions.len());
    let mut session_user_ids = HashSet::with_capacity(payload.sessions.len());
    for session in &payload.sessions {
        if !bounded_text(&session.connection_id, 256)
            || !connection_ids.insert(session.connection_id.as_str())
        {
            return error_response(StatusCode::BAD_REQUEST, "invalid_node_session");
        }
        session_user_ids.insert(session.user_id);
    }
    let reported_users = payload.online_user_count.max(session_user_ids.len() as u32);
    if reported_users > 65_536 {
        return error_response(StatusCode::BAD_REQUEST, "online_user_count_too_large");
    }
    let member_id = payload.member_id.unwrap_or_else(Uuid::new_v4);
    let status = if !payload.enabled {
        "disabled"
    } else if payload.ready {
        "online"
    } else {
        "offline"
    };
    let load_score = load_score(
        payload.connections,
        payload.capacity_connections,
        payload.cpu_millis,
        payload.memory_millis,
    );
    let load_status = json!({
        "connections": payload.connections,
        "capacity_connections": payload.capacity_connections,
        "cpu_millis": payload.cpu_millis,
        "memory_millis": payload.memory_millis,
        "online_user_count": reported_users,
    });
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let logical_exists = db_query("SELECT 1 FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 LIMIT 1")
        .bind(payload.logical_id)
        .fetch_optional(&mut *tx)
        .await;
    if !matches!(logical_exists, Ok(Some(_))) {
        return error_response(StatusCode::NOT_FOUND, "logical_node_not_found");
    }
    let member_row = db_query(
        "INSERT INTO node_members (tenant_id, id, logical_node_id, member_key, display_name, endpoint_host, endpoint_port, report_token_hash, status, lease_expires_at, last_seen_at, load_score, load_status, last_error, config_revision) \
         SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, $5, $6, $7, $8, now() + interval '90 seconds', now(), $9, $10, $11, 1 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL \
         ON CONFLICT (tenant_id, logical_node_id, member_key) DO UPDATE SET \
            display_name = EXCLUDED.display_name, endpoint_host = EXCLUDED.endpoint_host, endpoint_port = EXCLUDED.endpoint_port, \
            status = EXCLUDED.status, lease_expires_at = EXCLUDED.lease_expires_at, last_seen_at = EXCLUDED.last_seen_at, \
            load_score = EXCLUDED.load_score, load_status = EXCLUDED.load_status, last_error = EXCLUDED.last_error, updated_at = now() \
         RETURNING id",
    )
    .bind(member_id)
    .bind(payload.logical_id)
    .bind(&payload.member_key)
    .bind(if payload.display_name.is_empty() {
        payload.member_key.as_str()
    } else {
        payload.display_name.as_str()
    })
    .bind(&payload.endpoint_host)
    .bind(i32::from(payload.endpoint_port))
    .bind(Sha256::digest(payload.member_key.as_bytes()).to_vec())
    .bind(status)
    .bind(load_score)
    .bind(load_status)
    .bind(&payload.last_error)
    .fetch_one(&mut *tx)
    .await;
    let Ok(member_row) = member_row else {
        return error_response(StatusCode::CONFLICT, "node_member_rejected");
    };
    let stored_member_id = match member_row.try_get::<Uuid, _>("id") {
        Ok(id) => id,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid"),
    };
    if db_query("DELETE FROM online_sessions WHERE tenant_id = sevenboard_tenant_or_null() AND node_member_id = $1")
        .bind(stored_member_id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    for session in &payload.sessions {
        if db_query(
            "INSERT INTO online_sessions (node_member_id, connection_id, user_id, first_seen_at, last_seen_at, expires_at, bytes_up, bytes_down, metadata) \
             VALUES ($1, $2, $3, now(), now(), now() + interval '90 seconds', $4, $5, $6)",
        )
        .bind(stored_member_id)
        .bind(&session.connection_id)
        .bind(session.user_id)
        .bind(i64::try_from(session.bytes_up).unwrap_or(i64::MAX))
        .bind(i64::try_from(session.bytes_down).unwrap_or(i64::MAX))
        .bind(&session.metadata)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "node_session_user_unknown");
        }
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::OK,
        json!({
            "logical_id": payload.logical_id,
            "member_id": stored_member_id,
            "status": status,
            "online_session_count": payload.sessions.len(),
            "online_user_count": session_user_ids.len(),
            "reported_online_user_count": reported_users,
            "lease_seconds": 90,
        }),
    )
}
#[derive(Debug, Deserialize)]
pub(crate) struct NodeConfigPullRequest {
    logical_id: Uuid,
    member_id: Uuid,
    member_key: String,
    current_revision: Option<i64>,
}

pub(crate) async fn node_config_pull(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeConfigPullRequest>,
) -> Response {
    if !node_report_key_valid(&headers) {
        return error_response(StatusCode::UNAUTHORIZED, "node_report_unauthorized");
    }
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if !bounded_text(&payload.member_key, 160)
        || payload
            .current_revision
            .is_some_and(|revision| revision < 0)
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_config_pull");
    }
    let row = match db_query(
        "SELECT n.id, n.name, n.node_kind, n.enabled, n.desired_revision, \
                n.protocol_policy, n.route_policy, n.updated_at::text, \
                m.config_revision \
         FROM node_members m \
         JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE m.id = $1 AND m.logical_node_id = $2 AND m.member_key = $3 \
           AND m.status <> 'disabled' \
         LIMIT 1",
    )
    .bind(payload.member_id)
    .bind(payload.logical_id)
    .bind(&payload.member_key)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "node_member_not_found"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let desired_revision = row.try_get::<i64, _>("desired_revision").unwrap_or(0);
    let member_revision = row.try_get::<i64, _>("config_revision").unwrap_or(0);
    let revision = desired_revision.max(member_revision);
    let changed = payload.current_revision != Some(revision);
    let mut protocols = Vec::new();
    let mut certificates = Vec::new();
    if changed {
        let protocol_rows = match db_query(
            "SELECT protocol, enabled, config, revision, updated_at::text \
             FROM node_protocols WHERE logical_node_id = $1 ORDER BY protocol ASC",
        )
        .bind(payload.logical_id)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => rows,
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        };
        for protocol in protocol_rows {
            protocols.push(json!({
                "protocol": protocol.try_get::<String, _>("protocol").unwrap_or_default(),
                "enabled": protocol.try_get::<bool, _>("enabled").unwrap_or(false),
                "config": redact_config_value(&protocol.try_get::<Value, _>("config").unwrap_or_else(|_| json!({}))),
                "revision": protocol.try_get::<i64, _>("revision").unwrap_or(0),
                "updated_at": protocol.try_get::<String, _>("updated_at").unwrap_or_default(),
            }));
        }
        let certificate_rows = match db_query(
            "SELECT subject, secret_ref, state, not_before::text, not_after::text, renew_after::text, \
                    last_error, revision, updated_at::text \
             FROM node_certificates WHERE logical_node_id = $1 ORDER BY subject ASC",
        )
        .bind(payload.logical_id)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => rows,
            Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
        };
        for certificate in certificate_rows {
            certificates.push(json!({
                "subject": certificate.try_get::<String, _>("subject").unwrap_or_default(),
                "secret_ref": certificate.try_get::<String, _>("secret_ref").unwrap_or_default(),
                "state": certificate.try_get::<String, _>("state").unwrap_or_default(),
                "not_before": certificate.try_get::<Option<String>, _>("not_before").ok().flatten(),
                "not_after": certificate.try_get::<Option<String>, _>("not_after").ok().flatten(),
                "renew_after": certificate.try_get::<Option<String>, _>("renew_after").ok().flatten(),
                "last_error": certificate.try_get::<Option<String>, _>("last_error").ok().flatten(),
                "revision": certificate.try_get::<i64, _>("revision").unwrap_or(0),
                "updated_at": certificate.try_get::<String, _>("updated_at").unwrap_or_default(),
            }));
        }
    }
    json_response(
        StatusCode::OK,
        json!({
            "logical_id": payload.logical_id,
            "member_id": payload.member_id,
            "revision": revision,
            "changed": changed,
            "node": {
                "name": row.try_get::<String, _>("name").unwrap_or_default(),
                "node_kind": row.try_get::<String, _>("node_kind").unwrap_or_default(),
                "runtime_protocol": protocols::runtime_protocol(
                    &row.try_get::<String, _>("node_kind").unwrap_or_default(),
                    &row.try_get::<Value, _>("protocol_policy").unwrap_or_else(|_| json!({})),
                ),
                "spec_version": protocols::SPEC_VERSION,
                "enabled": row.try_get::<bool, _>("enabled").unwrap_or(false),
                "protocol_policy": redact_config_value(&row.try_get::<Value, _>("protocol_policy").unwrap_or_else(|_| json!({}))),
                "route_policy": redact_config_value(&row.try_get::<Value, _>("route_policy").unwrap_or_else(|_| json!({}))),
                "updated_at": row.try_get::<String, _>("updated_at").unwrap_or_default(),
            },
            "protocols": protocols,
            "certificates": certificates,
        }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct NodeCertificateReportRequest {
    logical_id: Uuid,
    member_id: Uuid,
    member_key: String,
    subject: String,
    secret_ref: String,
    state: String,
    not_before: Option<String>,
    not_after: Option<String>,
    renew_after: Option<String>,
    last_error: Option<String>,
    #[serde(default)]
    revision: i64,
}

pub(crate) async fn node_certificate_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<NodeCertificateReportRequest>,
) -> Response {
    if !node_report_key_valid(&headers) {
        return error_response(StatusCode::UNAUTHORIZED, "node_report_unauthorized");
    }
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let allowed_states = ["pending", "valid", "renewing", "failed", "revoked"];
    if !bounded_text(&payload.member_key, 160)
        || !bounded_text(&payload.subject, 255)
        || !bounded_text(&payload.secret_ref, 512)
        || !allowed_states.contains(&payload.state.as_str())
        || payload.revision < 0
        || payload
            .last_error
            .as_ref()
            .is_some_and(|value| value.len() > 2_000)
        || payload
            .not_before
            .as_ref()
            .is_some_and(|value| !bounded_text(value, 128))
        || payload
            .not_after
            .as_ref()
            .is_some_and(|value| !bounded_text(value, 128))
        || payload
            .renew_after
            .as_ref()
            .is_some_and(|value| !bounded_text(value, 128))
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_certificate_report");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let member = match db_query(
        "SELECT 1 FROM node_members WHERE id = $1 AND logical_node_id = $2 \
         AND member_key = $3 AND status <> 'disabled' LIMIT 1",
    )
    .bind(payload.member_id)
    .bind(payload.logical_id)
    .bind(&payload.member_key)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    if member.is_none() {
        return error_response(StatusCode::NOT_FOUND, "node_member_not_found");
    }
    let row = match db_query(
        "INSERT INTO node_certificates (id, logical_node_id, subject, secret_ref, state, not_before, not_after, renew_after, last_error, revision) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7::timestamptz, $8::timestamptz, $9, $10) \
         ON CONFLICT (logical_node_id, subject) DO UPDATE SET \
            secret_ref = EXCLUDED.secret_ref, state = EXCLUDED.state, not_before = EXCLUDED.not_before, \
            not_after = EXCLUDED.not_after, renew_after = EXCLUDED.renew_after, last_error = EXCLUDED.last_error, \
            revision = GREATEST(node_certificates.revision + 1, EXCLUDED.revision), updated_at = now() \
         RETURNING id, state, revision, not_after::text",
    )
    .bind(Uuid::new_v4())
    .bind(payload.logical_id)
    .bind(&payload.subject)
    .bind(&payload.secret_ref)
    .bind(&payload.state)
    .bind(payload.not_before.as_deref())
    .bind(payload.not_after.as_deref())
    .bind(payload.renew_after.as_deref())
    .bind(payload.last_error.as_deref())
    .bind(payload.revision)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "certificate_report_rejected"),
    };
    if db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), NULL, 'node.certificate.report', 'node_certificate', $1, 'success', $2 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(payload.subject.clone())
    .bind(json!({
        "logical_id": payload.logical_id,
        "member_id": payload.member_id,
        "state": payload.state,
    }))
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "audit_write_failed");
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::OK,
        json!({
            "id": row.try_get::<Uuid, _>("id").unwrap_or_default(),
            "logical_id": payload.logical_id,
            "member_id": payload.member_id,
            "state": row.try_get::<String, _>("state").unwrap_or_default(),
            "revision": row.try_get::<i64, _>("revision").unwrap_or(0),
            "not_after": row.try_get::<Option<String>, _>("not_after").ok().flatten(),
        }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct NodeListQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) cursor: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CreateNodeRequest {
    name: String,
    node_kind: String,
    protocol_policy: Option<Value>,
    route_policy: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CreateNodeMemberRequest {
    member_key: String,
    #[serde(default)]
    display_name: String,
    endpoint_host: String,
    endpoint_port: u16,
    #[serde(default)]
    compat_machine_id: Option<i64>,
}

pub(crate) async fn create_node_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<Uuid>,
    Json(payload): Json<CreateNodeMemberRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !bounded_text(&payload.member_key, 160)
        || !bounded_text(&payload.endpoint_host, 255)
        || payload.endpoint_port == 0
        || payload.compat_machine_id.is_some_and(|value| value <= 0)
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_node_member_fields");
    }
    let member_id = Uuid::new_v4();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let row = match db_query(
        "INSERT INTO node_members (tenant_id, id, logical_node_id, member_key, display_name, endpoint_host, endpoint_port, report_token_hash, status, config_revision, compat_machine_id) \
         SELECT sevenboard_tenant_or_null(), $1, id, $2, $3, $4, $5, $6, 'pending', desired_revision, COALESCE($7, nextval('sevenboard_compat_machine_id_seq')) \
         FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $8 AND enabled \
         RETURNING compat_machine_id, (SELECT compat_node_id FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $8) AS compat_node_id",
    )
    .bind(member_id)
    .bind(&payload.member_key)
    .bind(if payload.display_name.is_empty() {
        payload.member_key.as_str()
    } else {
        payload.display_name.as_str()
    })
    .bind(&payload.endpoint_host)
    .bind(i32::from(payload.endpoint_port))
    .bind(Sha256::digest(payload.member_key.as_bytes()).to_vec())
    .bind(payload.compat_machine_id)
    .bind(logical_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "logical_node_not_found"),
        Err(_) => return error_response(StatusCode::CONFLICT, "node_member_create_rejected"),
    };
    if db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, 'node.member.create', 'node_member', $2, 'success', $3 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin_id)
    .bind(member_id.to_string())
    .bind(json!({"logical_id": logical_id}))
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "audit_write_failed");
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::CREATED,
        json!({
            "member_id": member_id,
            "logical_id": logical_id,
            "compat_node_id": row.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
            "compat_machine_id": row.try_get::<i64, _>("compat_machine_id").unwrap_or_default(),
            "status": "pending"
        }),
    )
}

#[derive(Debug, Serialize)]
struct NodeMemberItem {
    id: Uuid,
    compat_machine_id: i64,
    traffic_mode: String,
    display_name: String,
    endpoint_host: String,
    endpoint_port: i32,
    status: String,
    lease_expires_at: Option<String>,
    last_seen_at: Option<String>,
    load_score: f64,
    load_status: Value,
    last_error: Option<String>,
    config_revision: i64,
    created_at: String,
    updated_at: String,
}

fn node_member_item(row: &PgRow) -> Option<NodeMemberItem> {
    Some(NodeMemberItem {
        id: row.try_get("id").ok()?,
        compat_machine_id: row.try_get("compat_machine_id").ok()?,
        traffic_mode: row.try_get("traffic_mode").ok()?,
        display_name: row.try_get("display_name").ok()?,
        endpoint_host: row.try_get("endpoint_host").ok()?,
        endpoint_port: row.try_get("endpoint_port").ok()?,
        status: row.try_get("status").ok()?,
        lease_expires_at: row.try_get("lease_expires_at").ok()?,
        last_seen_at: row.try_get("last_seen_at").ok()?,
        load_score: row.try_get("load_score").ok()?,
        load_status: redact_config_value(&row.try_get("load_status").ok()?),
        last_error: row.try_get("last_error").ok()?,
        config_revision: row.try_get("config_revision").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn get_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<Uuid>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let node = match db_query(
        "SELECT id, compat_node_id, name, node_kind, enabled, desired_revision, \
                protocol_policy, route_policy, created_at::text, updated_at::text, \
                FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_unix \
         FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1",
    )
    .bind(logical_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "logical_node_not_found"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let members = match db_query(
        "SELECT id, compat_machine_id, traffic_mode, display_name, endpoint_host, endpoint_port, status, \
                lease_expires_at::text, last_seen_at::text, load_score, load_status, last_error, \
                config_revision, created_at::text, updated_at::text \
         FROM node_members WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1 ORDER BY id ASC LIMIT 501",
    )
    .bind(logical_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let members_truncated = members.len() > 500;
    let mut member_items = Vec::with_capacity(members.len().min(500));
    for row in members.iter().take(500) {
        let Some(member) = node_member_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        member_items.push(member);
    }
    json_response(
        StatusCode::OK,
        json!({
            "id": node.try_get::<Uuid, _>("id").unwrap_or(logical_id),
            "compat_node_id": node.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
            "name": node.try_get::<String, _>("name").unwrap_or_default(),
            "node_kind": node.try_get::<String, _>("node_kind").unwrap_or_default(),
            "enabled": node.try_get::<bool, _>("enabled").unwrap_or(false),
            "desired_revision": node.try_get::<i64, _>("desired_revision").unwrap_or_default(),
            "protocol_policy": redact_config_value(&node.try_get::<Value, _>("protocol_policy").unwrap_or_else(|_| json!({}))),
            "route_policy": redact_config_value(&node.try_get::<Value, _>("route_policy").unwrap_or_else(|_| json!({}))),
            "created_at": node.try_get::<String, _>("created_at").unwrap_or_default(),
            "updated_at": node.try_get::<String, _>("updated_at").unwrap_or_default(),
            "updated_unix": node.try_get::<i64, _>("updated_unix").unwrap_or_default(),
            "members": member_items,
            "members_truncated": members_truncated,
        }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct UpdateNodeRequest {
    name: Option<String>,
    node_kind: Option<String>,
    enabled: Option<bool>,
    protocol_policy: Option<Value>,
    route_policy: Option<Value>,
    expected_updated_unix: Option<i64>,
}

pub(crate) async fn update_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<Uuid>,
    Json(payload): Json<UpdateNodeRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    if payload.name.is_none()
        && payload.node_kind.is_none()
        && payload.enabled.is_none()
        && payload.protocol_policy.is_none()
        && payload.route_policy.is_none()
    {
        return error_response(StatusCode::BAD_REQUEST, "empty_node_update");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let current = match db_query(
        "SELECT name, node_kind, enabled, protocol_policy, route_policy, updated_at, \
                FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_unix \
         FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 FOR UPDATE",
    )
    .bind(logical_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "logical_node_not_found"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    if let Some(expected) = payload.expected_updated_unix {
        let actual = current
            .try_get::<i64, _>("updated_unix")
            .unwrap_or_default();
        if expected != actual {
            return error_response(StatusCode::CONFLICT, "node_version_conflict");
        }
    }
    let current_name = current.try_get::<String, _>("name").unwrap_or_default();
    let current_node_kind = current
        .try_get::<String, _>("node_kind")
        .unwrap_or_default();
    let name = payload
        .name
        .as_deref()
        .unwrap_or(current_name.as_str())
        .trim()
        .to_owned();
    let node_kind = payload
        .node_kind
        .as_deref()
        .unwrap_or(current_node_kind.as_str())
        .trim()
        .to_ascii_lowercase();
    let enabled = payload
        .enabled
        .unwrap_or_else(|| current.try_get::<bool, _>("enabled").unwrap_or(false));
    let mut protocol_policy = payload.protocol_policy.unwrap_or_else(|| {
        current
            .try_get::<Value, _>("protocol_policy")
            .unwrap_or_else(|_| json!({}))
    });
    let route_policy = payload.route_policy.unwrap_or_else(|| {
        current
            .try_get::<Value, _>("route_policy")
            .unwrap_or_else(|_| json!({}))
    });
    if !bounded_text(&name, 160)
        || !bounded_text(&node_kind, 64)
        || !bounded_json(&protocol_policy, 64 * 1024)
        || !bounded_json(&route_policy, 64 * 1024)
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_node_fields");
    }
    if node_kind == "hysteria"
        && let Err(error) = protocols::normalize_hysteria_bandwidth(&mut protocol_policy)
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": error.code, "field": error.field }),
        );
    }
    if let Err(error) = protocols::validate_policy(&node_kind, &protocol_policy) {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": error.code, "field": error.field }),
        );
    }
    let row = match db_query(
        "UPDATE logical_nodes SET name = $1, node_kind = $2, enabled = $3, \
                protocol_policy = $4, route_policy = $5, desired_revision = desired_revision + 1, \
                updated_at = now() WHERE tenant_id = sevenboard_tenant_or_null() AND id = $6 \
         RETURNING id, compat_node_id, desired_revision, updated_at::text",
    )
    .bind(&name)
    .bind(&node_kind)
    .bind(enabled)
    .bind(&protocol_policy)
    .bind(&route_policy)
    .bind(logical_id)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => return error_response(StatusCode::CONFLICT, "node_update_rejected"),
    };
    if db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, 'node.update', 'logical_node', $2, 'success', $3 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin_id)
    .bind(logical_id.to_string())
    .bind(json!({
        "name": name,
        "node_kind": node_kind,
        "enabled": enabled,
        "desired_revision": row.try_get::<i64, _>("desired_revision").unwrap_or_default(),
    }))
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "audit_write_failed");
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::OK,
        json!({
            "id": row.try_get::<Uuid, _>("id").unwrap_or(logical_id),
            "compat_node_id": row.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
            "name": name,
            "node_kind": node_kind,
            "enabled": enabled,
            "desired_revision": row.try_get::<i64, _>("desired_revision").unwrap_or_default(),
            "updated_at": row.try_get::<String, _>("updated_at").unwrap_or_default(),
        }),
    )
}

#[derive(Debug, Serialize)]
struct NodeItem {
    id: Uuid,
    compat_node_id: i64,
    name: String,
    node_kind: String,
    enabled: bool,
    desired_revision: i64,
    member_count: i64,
    online_member_count: i64,
    created_at: String,
    updated_at: String,
}

fn node_item(row: &PgRow) -> Option<NodeItem> {
    Some(NodeItem {
        id: row.try_get("id").ok()?,
        compat_node_id: row.try_get("compat_node_id").ok()?,
        name: row.try_get("name").ok()?,
        node_kind: row.try_get("node_kind").ok()?,
        enabled: row.try_get("enabled").ok()?,
        desired_revision: row.try_get("desired_revision").ok()?,
        member_count: row.try_get("member_count").ok()?,
        online_member_count: row.try_get("online_member_count").ok()?,
        created_at: row.try_get::<String, _>("created_at").ok()?,
        updated_at: row.try_get::<String, _>("updated_at").ok()?,
    })
}

#[derive(Debug, Serialize)]
struct FabricNodeItem {
    logical_id: Uuid,
    name: String,
    node_kind: String,
    enabled: bool,
    desired_revision: i64,
    member_count: i64,
    online_member_count: i64,
    online_session_count: i64,
    online_user_count: i64,
    traffic_up_bytes: i64,
    traffic_down_bytes: i64,
    created_at: String,
    updated_at: String,
}

fn fabric_node_item(row: &PgRow) -> Option<FabricNodeItem> {
    Some(FabricNodeItem {
        logical_id: row.try_get("id").ok()?,
        name: row.try_get("name").ok()?,
        node_kind: row.try_get("node_kind").ok()?,
        enabled: row.try_get("enabled").ok()?,
        desired_revision: row.try_get("desired_revision").ok()?,
        member_count: row.try_get("member_count").ok()?,
        online_member_count: row.try_get("online_member_count").ok()?,
        online_session_count: row.try_get("online_session_count").ok()?,
        online_user_count: row.try_get("online_user_count").ok()?,
        traffic_up_bytes: row.try_get("traffic_up_bytes").ok()?,
        traffic_down_bytes: row.try_get("traffic_down_bytes").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_fabric_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<NodeListQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200) as i64;
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let rows = match db_query(
        "SELECT n.id, n.compat_node_id, n.name, n.node_kind, n.enabled, n.desired_revision, \
                n.created_at::text, n.updated_at::text, \
                (SELECT COUNT(*)::bigint FROM node_members m \
                 WHERE m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id) AS member_count, \
                (SELECT COUNT(*)::bigint FROM node_members m \
                 WHERE m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id AND m.status = 'online') AS online_member_count, \
                (SELECT COUNT(*)::bigint FROM online_sessions s \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = s.node_member_id \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id AND s.expires_at > now()) AS online_session_count, \
                (SELECT COUNT(DISTINCT s.user_id)::bigint FROM online_sessions s \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = s.node_member_id \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id AND s.expires_at > now()) AS online_user_count, \
                GREATEST(0, (SELECT COALESCE(SUM(b.total_up), 0)::bigint FROM traffic_batches b \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = b.node_member_id \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id) \
                 - COALESCE((SELECT baseline_up_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = n.id), 0)) AS traffic_up_bytes, \
                GREATEST(0, (SELECT COALESCE(SUM(b.total_down), 0)::bigint FROM traffic_batches b \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = b.node_member_id \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id) \
                 - COALESCE((SELECT baseline_down_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = n.id), 0)) AS traffic_down_bytes \
         FROM logical_nodes n \
         WHERE n.tenant_id = sevenboard_tenant_or_null() AND n.id > $1 \
         ORDER BY n.id ASC \
         LIMIT $2",
    )
    .bind(cursor)
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = fabric_node_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = if has_more {
        items.last().map(|item| item.logical_id.to_string())
    } else {
        None
    };
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit }),
    )
}

#[derive(Debug, Serialize)]
struct FabricMemberDetail {
    id: Uuid,
    compat_machine_id: i64,
    display_name: String,
    endpoint_host: String,
    endpoint_port: i32,
    status: String,
    fresh: bool,
    lease_expires_at: Option<String>,
    last_seen_at: Option<String>,
    load_score: f64,
    load_status: Value,
    online_session_count: i64,
    online_user_count: i64,
    traffic_up_bytes: i64,
    traffic_down_bytes: i64,
    last_error: Option<String>,
    config_revision: i64,
    updated_at: String,
}

pub(crate) async fn fabric_node_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<Uuid>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let node = match db_query(
        "SELECT n.id, n.compat_node_id, n.name, n.node_kind, n.enabled, n.desired_revision, \
                n.protocol_policy, n.route_policy, n.created_at::text, n.updated_at::text, \
                (SELECT COUNT(*)::bigint FROM online_sessions s \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = s.node_member_id \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id AND s.expires_at > now()) AS online_session_count, \
                (SELECT COUNT(DISTINCT s.user_id)::bigint FROM online_sessions s \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = s.node_member_id \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id AND s.expires_at > now()) AS online_user_count, \
                GREATEST(0, (SELECT COALESCE(SUM(b.total_up), 0)::bigint FROM traffic_batches b \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = b.node_member_id \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id) \
                 - COALESCE((SELECT baseline_up_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = n.id), 0)) AS traffic_up_bytes, \
                GREATEST(0, (SELECT COALESCE(SUM(b.total_down), 0)::bigint FROM traffic_batches b \
                 JOIN node_members m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = b.node_member_id \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = n.id) \
                 - COALESCE((SELECT baseline_down_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = n.id), 0)) AS traffic_down_bytes \
         FROM logical_nodes n WHERE n.tenant_id = sevenboard_tenant_or_null() AND n.id = $1",
    )
    .bind(logical_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "logical_node_not_found"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let rows = match db_query(
        "SELECT m.id, m.compat_machine_id, m.display_name, m.endpoint_host, m.endpoint_port, \
                m.status, (m.lease_expires_at IS NOT NULL AND m.lease_expires_at > now()) AS fresh, \
                m.lease_expires_at::text, m.last_seen_at::text, m.load_score, m.load_status, \
                (SELECT COUNT(*)::bigint FROM online_sessions s \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND s.node_member_id = m.id AND s.expires_at > now()) AS online_session_count, \
                (SELECT COUNT(DISTINCT s.user_id)::bigint FROM online_sessions s \
                 WHERE s.tenant_id = sevenboard_tenant_or_null() AND s.node_member_id = m.id AND s.expires_at > now()) AS online_user_count, \
                (SELECT COALESCE(SUM(b.total_up), 0)::bigint FROM traffic_batches b \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND b.node_member_id = m.id) AS traffic_up_bytes, \
                (SELECT COALESCE(SUM(b.total_down), 0)::bigint FROM traffic_batches b \
                 WHERE b.tenant_id = sevenboard_tenant_or_null() AND b.node_member_id = m.id) AS traffic_down_bytes, \
                m.last_error, m.config_revision, m.updated_at::text \
         FROM node_members m WHERE m.tenant_id = sevenboard_tenant_or_null() AND m.logical_node_id = $1 \
         ORDER BY m.status ASC, m.load_score ASC, m.id ASC LIMIT 501",
    )
    .bind(logical_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let members_truncated = rows.len() > 500;
    let mut members = Vec::with_capacity(rows.len().min(500));
    for row in rows.iter().take(500) {
        members.push(FabricMemberDetail {
            id: row.try_get("id").unwrap_or_default(),
            compat_machine_id: row.try_get("compat_machine_id").unwrap_or_default(),
            display_name: row.try_get("display_name").unwrap_or_default(),
            endpoint_host: row.try_get("endpoint_host").unwrap_or_default(),
            endpoint_port: row.try_get("endpoint_port").unwrap_or_default(),
            status: row.try_get("status").unwrap_or_default(),
            fresh: row.try_get("fresh").unwrap_or(false),
            lease_expires_at: row.try_get("lease_expires_at").ok(),
            last_seen_at: row.try_get("last_seen_at").ok(),
            load_score: row.try_get("load_score").unwrap_or_default(),
            load_status: redact_config_value(
                &row.try_get("load_status").unwrap_or_else(|_| json!({})),
            ),
            online_session_count: row.try_get("online_session_count").unwrap_or_default(),
            online_user_count: row.try_get("online_user_count").unwrap_or_default(),
            traffic_up_bytes: row.try_get("traffic_up_bytes").unwrap_or_default(),
            traffic_down_bytes: row.try_get("traffic_down_bytes").unwrap_or_default(),
            last_error: row.try_get("last_error").ok(),
            config_revision: row.try_get("config_revision").unwrap_or_default(),
            updated_at: row.try_get("updated_at").unwrap_or_default(),
        });
    }
    let recommended_member = members
        .iter()
        .find(|member| member.status == "online" && member.fresh)
        .map(|member| {
            json!({
                "member_id": member.id,
                "compat_machine_id": member.compat_machine_id,
                "endpoint_host": member.endpoint_host,
                "endpoint_port": member.endpoint_port,
                "load_score": member.load_score,
            })
        });
    json_response(
        StatusCode::OK,
        json!({
            "logical_id": node.try_get::<Uuid, _>("id").unwrap_or(logical_id),
            "compat_node_id": node.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
            "name": node.try_get::<String, _>("name").unwrap_or_default(),
            "node_kind": node.try_get::<String, _>("node_kind").unwrap_or_default(),
            "enabled": node.try_get::<bool, _>("enabled").unwrap_or(false),
            "desired_revision": node.try_get::<i64, _>("desired_revision").unwrap_or_default(),
            "protocol_policy": redact_config_value(&node.try_get::<Value, _>("protocol_policy").unwrap_or_else(|_| json!({}))),
            "route_policy": redact_config_value(&node.try_get::<Value, _>("route_policy").unwrap_or_else(|_| json!({}))),
            "online_session_count": node.try_get::<i64, _>("online_session_count").unwrap_or_default(),
            "online_user_count": node.try_get::<i64, _>("online_user_count").unwrap_or_default(),
            "traffic_up_bytes": node.try_get::<i64, _>("traffic_up_bytes").unwrap_or_default(),
            "traffic_down_bytes": node.try_get::<i64, _>("traffic_down_bytes").unwrap_or_default(),
            "created_at": node.try_get::<String, _>("created_at").unwrap_or_default(),
            "updated_at": node.try_get::<String, _>("updated_at").unwrap_or_default(),
            "members": members,
            "members_truncated": members_truncated,
            "recommended_member": recommended_member,
        }),
    )
}

#[derive(Debug, Serialize)]
struct AdminCertificateItem {
    id: Uuid,
    logical_node_id: Uuid,
    subject: String,
    secret_ref: String,
    state: String,
    not_before: Option<String>,
    not_after: Option<String>,
    renew_after: Option<String>,
    last_error: Option<String>,
    revision: i64,
    created_at: String,
    updated_at: String,
}

fn admin_certificate_item(row: &PgRow) -> Option<AdminCertificateItem> {
    Some(AdminCertificateItem {
        id: row.try_get("id").ok()?,
        logical_node_id: row.try_get("logical_node_id").ok()?,
        subject: row.try_get("subject").ok()?,
        secret_ref: row.try_get("secret_ref").ok()?,
        state: row.try_get("state").ok()?,
        not_before: row.try_get("not_before").ok()?,
        not_after: row.try_get("not_after").ok()?,
        renew_after: row.try_get("renew_after").ok()?,
        last_error: row.try_get("last_error").ok()?,
        revision: row.try_get("revision").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_certificates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = page_limit(query.limit);
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let search = page_search(query.search).unwrap_or_default();
    let rows = match db_query(
        "SELECT id, logical_node_id, subject, secret_ref, state, not_before::text, not_after::text, \
                renew_after::text, last_error, revision, created_at::text, updated_at::text \
         FROM node_certificates \
         WHERE id > $1 AND ($2 = '' OR position($2 in lower(subject)) > 0) \
         ORDER BY id ASC LIMIT $3",
    )
    .bind(cursor)
    .bind(search.clone())
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = admin_certificate_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| items.last().map(|item| item.id.to_string()))
        .flatten();
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit, "search": search }),
    )
}

pub(crate) async fn list_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<NodeListQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200) as i64;
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let rows = match db_query(
        "SELECT n.id, n.compat_node_id, n.name, n.node_kind, n.enabled, n.desired_revision, \
                n.created_at::text, n.updated_at::text, \
                COUNT(m.id)::bigint AS member_count, \
                COUNT(m.id) FILTER (WHERE m.status = 'online')::bigint AS online_member_count \
         FROM logical_nodes n \
         LEFT JOIN node_members m ON m.logical_node_id = n.id \
         WHERE n.id > $1 \
         GROUP BY n.id \
         ORDER BY n.id ASC \
         LIMIT $2",
    )
    .bind(cursor)
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            let _ = error;
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = node_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = if has_more {
        items.last().map(|item| item.id.to_string())
    } else {
        None
    };
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit }),
    )
}

async fn fabric_audit(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    admin_id: i64,
    action: &str,
    resource_type: &str,
    resource_id: Uuid,
    details: Value,
) -> Result<(), ()> {
    db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,'success',$5 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(admin_id).bind(action).bind(resource_type).bind(resource_id.to_string()).bind(details)
        .execute(&mut **tx).await.map(|_| ()).map_err(|_| ())
}

pub(crate) async fn create_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<CreateNodeRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let name = payload.name.trim();
    let node_kind = payload.node_kind.trim();
    if name.is_empty() || name.len() > 160 || node_kind.is_empty() || node_kind.len() > 64 {
        return error_response(StatusCode::BAD_REQUEST, "invalid_node_fields");
    }
    let node_kind = node_kind.to_ascii_lowercase();
    let node_kind = node_kind.as_str();
    let mut protocol_policy = payload.protocol_policy.unwrap_or_else(|| json!({}));
    let route_policy = payload.route_policy.unwrap_or_else(|| json!({}));
    if node_kind == "hysteria"
        && let Err(error) = protocols::normalize_hysteria_bandwidth(&mut protocol_policy)
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": error.code, "field": error.field }),
        );
    }
    if let Err(error) = protocols::validate_policy(node_kind, &protocol_policy) {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": error.code, "field": error.field }),
        );
    }
    if node_kind == "mieru" {
        protocols::normalize_mieru_transport(&mut protocol_policy);
    }
    if !bounded_json(&protocol_policy, 64 * 1024) || !bounded_json(&route_policy, 64 * 1024) {
        return error_response(StatusCode::BAD_REQUEST, "invalid_node_fields");
    }
    let node_id = Uuid::new_v4();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let inserted = match db_query(
        "INSERT INTO logical_nodes (tenant_id, id, name, node_kind, protocol_policy, route_policy) \
         SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, $5 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(node_id)
    .bind(name)
    .bind(node_kind)
    .bind(protocol_policy)
    .bind(route_policy)
    .execute(&mut *tx)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            match db_query("SELECT compat_node_id FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1")
                .bind(node_id)
                .fetch_one(&mut *tx)
                .await
            {
                Ok(row) => row,
                Err(_) => {
                    return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
                }
            }
        }
        _ => return error_response(StatusCode::CONFLICT, "node_create_rejected"),
    };
    if db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, 'node.create', 'logical_node', $2, 'success', '{}'::jsonb \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin_id)
    .bind(node_id.to_string())
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "audit_write_failed");
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::CREATED,
        json!({
            "id": node_id,
            "compat_node_id": inserted.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
            "name": name,
            "node_kind": node_kind,
            "enabled": true
        }),
    )
}

async fn admin_node_compat_id(tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>, compat: i64) -> Result<Uuid, &'static str> {
    db_query("SELECT id FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND compat_node_id=$1 FOR UPDATE")
        .bind(compat).fetch_optional(&mut **tx).await.map_err(|_| "database_unavailable")?
        .map(|row| row.get("id")).ok_or("node_not_found")
}

pub(crate) async fn xboard_admin_node_traffic_mode(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let payload = parse_body(&headers, &body).unwrap_or_default();
    let Some(compat) = payload.get("id").and_then(fabric_integer).filter(|value| *value > 0) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(mode) = payload.get("traffic_mode").and_then(Value::as_str).map(str::trim) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "traffic_mode 格式有误");
    };
    if !matches!(mode, "legacy" | "batch_v1") {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "traffic_mode 格式有误");
    }
    let result = async {
        let mut tx = pool.begin().await.map_err(|_| "write_failed")?;
        let node = admin_node_compat_id(&mut tx, compat).await?;
        let active = db_query(
            "SELECT 1 FROM online_sessions s JOIN node_members m ON m.id = s.node_member_id \
             WHERE s.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() \
               AND m.logical_node_id = $1 AND s.expires_at > now() LIMIT 1",
        )
        .bind(node)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?
        .is_some();
        if active {
            return Err("node_has_online_sessions");
        }
        let recent = db_query(
            "SELECT 1 FROM node_members WHERE tenant_id = sevenboard_tenant_or_null() \
             AND logical_node_id = $1 AND last_seen_at > now() - interval '90 seconds' LIMIT 1",
        )
        .bind(node)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?
        .is_some();
        if recent {
            return Err("node_is_online");
        }
        let recent_batch = db_query(
            "SELECT 1 FROM traffic_batches b JOIN node_members m ON m.id = b.node_member_id \
             WHERE b.tenant_id = sevenboard_tenant_or_null() AND m.tenant_id = sevenboard_tenant_or_null() \
               AND m.logical_node_id = $1 AND b.accepted_at > now() - interval '90 seconds' LIMIT 1",
        )
        .bind(node)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?
        .is_some();
        if recent_batch {
            return Err("node_has_recent_batches");
        }
        let changed = db_query(
            "UPDATE node_members SET traffic_mode = $2, config_revision = config_revision + 1, updated_at = now() \
             WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1",
        )
        .bind(node)
        .bind(mode)
        .execute(&mut *tx)
        .await
        .map_err(|_| "write_failed")?
        .rows_affected();
        let revision: i64 = db_query(
            "UPDATE logical_nodes SET desired_revision = desired_revision + 1, updated_at = now() \
             WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 RETURNING desired_revision",
        )
        .bind(node)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| "write_failed")?
        .get(0);
        fabric_audit(
            &mut tx,
            admin,
            "node.traffic_mode",
            "logical_node",
            node,
            json!({"compat_node_id": compat, "traffic_mode": mode, "members": changed}),
        )
        .await
        .map_err(|_| "audit_write_failed")?;
        tx.commit().await.map_err(|_| "write_failed")?;
        Ok::<_, &'static str>((changed, revision))
    }
    .await;
    match result {
        Ok((changed, revision)) => passport_ok(json!({
            "id": compat,
            "traffic_mode": mode,
            "members": changed,
            "desired_revision": revision,
        })),
        Err("node_not_found") => passport_fail(StatusCode::BAD_REQUEST, "服务器不存在"),
        Err("node_has_online_sessions") => passport_fail(StatusCode::CONFLICT, "节点仍有在线会话，请先停机并等待会话过期"),
        Err("node_is_online") => passport_fail(StatusCode::CONFLICT, "节点仍在线，请先停止节点"),
        Err("node_has_recent_batches") => passport_fail(StatusCode::CONFLICT, "节点最近仍有流量批次，请先等待对账完成"),
        Err(_) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败"),
    }
}

pub(crate) async fn xboard_admin_node_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // 与同族 server/manage/* 一致：owner 门禁 + passport 信封（上游 admin 中间件 403 data=null），
    // 不再用 require_admin_permission 的 401 `{"error":...}` 形状。
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    // 上游 `validate(['id' => 'required|integer'])`：缺失/非整数一律 422（原实现回 400「服务器不存在」）。
    let payload = parse_body(&headers, &body).unwrap_or_default();
    let Some(compat) = payload.get("id").and_then(fabric_integer) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let result = async {
        let mut tx = pool.begin().await.map_err(|_| "write_failed")?;
        let node = admin_node_compat_id(&mut tx, compat).await?;
        // 基线对 logical_nodes 是 ON DELETE RESTRICT 外键，而上游没有这张表：先删基线，
        // 否则重置过流量的节点永远删不掉（原实现直接回 409「删除失败」）。
        db_query("DELETE FROM node_traffic_reset_baselines WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1")
            .bind(node)
            .execute(&mut *tx)
            .await
            .map_err(|_| "delete_failed")?;
        db_query("DELETE FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
            .bind(node)
            .execute(&mut *tx)
            .await
            .map_err(|_| "delete_failed")?;
        fabric_audit(&mut tx, admin, "node.drop", "logical_node", node, json!({"compat_node_id": compat}))
            .await
            .map_err(|_| "audit_write_failed")?;
        tx.commit().await.map_err(|_| "write_failed")
    }
    .await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err("node_not_found") => passport_fail(StatusCode::BAD_REQUEST, "服务器不存在"),
        Err("delete_failed") => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "删除失败"),
        Err("audit_write_failed") => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

fn fabric_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as usize;
        let b = chunk.get(1).copied().unwrap_or(0) as usize;
        let c = chunk.get(2).copied().unwrap_or(0) as usize;
        output.push(TABLE[a >> 2] as char);
        output.push(TABLE[((a & 3) << 4) | (b >> 4)] as char);
        output.push(if chunk.len() > 1 { TABLE[((b & 15) << 2) | (c >> 6)] as char } else { '=' });
        output.push(if chunk.len() > 2 { TABLE[c & 63] as char } else { '=' });
    }
    output
}

fn fabric_pem_base64(bytes: &[u8]) -> String {
    let encoded = fabric_base64(bytes);
    let mut wrapped = String::with_capacity(encoded.len() + encoded.len().div_ceil(64));
    for chunk in encoded.as_bytes().chunks(64) {
        wrapped.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        wrapped.push('\n');
    }
    wrapped
}

/// Builds an ECHConfigList PEM and matching ECH keys PEM (draft-ietf-tls-esni-18, X25519).
pub(crate) fn ech_key_pair(public_name: &str) -> Option<(String, String)> {
    if public_name.is_empty() || public_name.len() > 253 { return None; }
    let mut key_material = [0_u8;33]; random_fill(&mut key_material).ok()?;
    let private = &key_material[..32];
    let config_id = key_material[32];
    let private_array: [u8; 32] = private.try_into().ok()?;
    let public_key = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(private_array)).to_bytes();
    let mut contents = Vec::new(); contents.push(config_id); contents.extend_from_slice(&0x0020_u16.to_be_bytes()); contents.extend_from_slice(&32_u16.to_be_bytes()); contents.extend_from_slice(&public_key); contents.extend_from_slice(&8_u16.to_be_bytes()); contents.extend_from_slice(&[0,1,0,1,0,1,0,3]); contents.push(0); contents.push(public_name.len() as u8); contents.extend_from_slice(public_name.as_bytes()); contents.extend_from_slice(&0_u16.to_be_bytes());
    let mut ech = Vec::new(); ech.extend_from_slice(&0xfe0d_u16.to_be_bytes()); ech.extend_from_slice(&(contents.len() as u16).to_be_bytes()); ech.extend_from_slice(&contents);
    let mut list = Vec::new(); list.extend_from_slice(&(ech.len() as u16).to_be_bytes()); list.extend_from_slice(&ech);
    let mut keys = Vec::new(); keys.extend_from_slice(&32_u16.to_be_bytes()); keys.extend_from_slice(private); keys.extend_from_slice(&(ech.len() as u16).to_be_bytes()); keys.extend_from_slice(&ech);
    let config = format!("-----BEGIN ECH CONFIGS-----\n{}-----END ECH CONFIGS-----", fabric_pem_base64(&list));
    let key = format!("-----BEGIN ECH KEYS-----\n{}-----END ECH KEYS-----", fabric_pem_base64(&keys));
    Some((config, key))
}

/// `GET server/machine/nodes?machine_id=` — upstream `MachineController::nodes`.
///
/// 上游校验 `machine_id: required|integer|exists:v2_server_machine,id`，三类失败一律 422；
/// 本实现沿用同族 machine/* 的 passport 信封与 owner 门禁（上游 admin 中间件 403），
/// 缺失/非数字/未知 id 均回 422「机器不存在」，不返回空数组冒充成功。
/// 上游只 `orderBy('sort')`，这里追加 `compat_node_id` 作为稳定次序，避免同 sort 行顺序抖动。
pub(crate) async fn xboard_admin_machine_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<MachineHistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Ok(Query(query)) = query else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在");
    };
    let result = async {
        let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
        db_query("SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 FOR SHARE")
            .bind(query.machine_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| "database_unavailable")?
            .ok_or("machine_not_found")?;
        let rows = db_query(
            "SELECT n.compat_node_id AS id, n.name, n.node_kind AS type, \
                    COALESCE(n.protocol_policy->>'host', '') AS host, \
                    COALESCE(n.protocol_policy->>'port', '') AS port, \
                    n.show, n.enabled, n.sort \
             FROM logical_nodes n \
             JOIN machines m ON m.tenant_id = sevenboard_tenant_or_null() AND m.id = n.machine_id \
             WHERE n.tenant_id = sevenboard_tenant_or_null() AND m.compat_machine_id = $1 \
             ORDER BY n.sort, n.compat_node_id",
        )
        .bind(query.machine_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?;
        let nodes = rows
            .iter()
            .map(|r| {
                json!({
                    "id": r.get::<i64, _>("id"),
                    "name": r.get::<String, _>("name"),
                    "type": r.get::<String, _>("type"),
                    "host": r.get::<String, _>("host"),
                    "port": r.get::<String, _>("port"),
                    "show": r.get::<bool, _>("show"),
                    "enabled": r.get::<bool, _>("enabled"),
                    "sort": r.get::<i32, _>("sort"),
                })
            })
            .collect::<Vec<_>>();
        tx.commit().await.map_err(|_| "database_unavailable")?;
        Ok::<_, &'static str>(nodes)
    }
    .await;
    match result {
        Ok(nodes) => passport_ok(json!(nodes)),
        Err("machine_not_found") => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}
