//! XBoard admin server groups (`/api/v2/{admin}/server/group/*`).
//!
//! Mirrors upstream `V2/Admin/Server/GroupController` (`fetch`, `save`, `drop`) over
//! `node_groups` / `node_group_memberships` (0017). `id` is the tenant-scoped
//! `compat_group_id`.
//!
//! Deliberate divergences from upstream:
//!   * Permission: owner only (same as the node workspace); writes are audited.
//!   * Plans and users have no group column in this schema, so `users_count` is always 0
//!     and `drop` only guards node membership (upstream also guards plans/users).
//!   * Saving an unknown `id` fails with 400 instead of creating a new group.
use super::*;
use axum::body::Bytes;

const OWNER: &str = "owner";

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

pub(crate) async fn server_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(PgPool, i64), Box<Response>> {
    let pool = state.pool.as_ref().ok_or_else(|| Box::new(unavailable()))?;
    let admin = xboard_admin_access(headers, pool, OWNER)
        .await
        .map_err(Box::new)?;
    Ok((pool.clone(), admin))
}

pub(crate) fn body_i64(map: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

pub(crate) async fn server_audit(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    admin: i64,
    action: &str,
    resource_type: &str,
    resource_id: String,
    details: Value,
) -> Result<(), sqlx_core::Error> {
    db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, $2, $3, $4, 'success', $5)",
    )
    .bind(admin)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// `GET server/group/fetch`
pub(crate) async fn xboard_admin_group_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let rows = db_query(
        "SELECT g.compat_group_id AS id, g.name, \
                FLOOR(EXTRACT(EPOCH FROM g.created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM g.updated_at))::bigint AS updated_at, \
                (SELECT count(*)::bigint FROM node_group_memberships m \
                  WHERE m.tenant_id = sevenboard_tenant_or_null() AND m.group_id = g.id) AS server_count \
         FROM node_groups g WHERE g.tenant_id = sevenboard_tenant_or_null() ORDER BY g.compat_group_id DESC",
    )
    .fetch_all(&pool)
    .await;
    let Ok(rows) = rows else {
        return unavailable();
    };
    passport_ok(json!(
        rows.iter()
            .map(|r| json!({
                "id": r.get::<i64, _>("id"),
                "name": r.get::<String, _>("name"),
                "users_count": 0,
                "server_count": r.get::<i64, _>("server_count"),
                "created_at": r.get::<i64, _>("created_at"),
                "updated_at": r.get::<i64, _>("updated_at"),
            }))
            .collect::<Vec<_>>()
    ))
}

/// `POST server/group/save {id?, name}`
pub(crate) async fn xboard_admin_group_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if name.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "组名不能为空");
    }
    if name.chars().count() > 100 || name.chars().any(char::is_control) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "组名最多100个字符");
    }
    let id = body_i64(&map, "id").filter(|n| *n > 0);
    let result = async {
        let mut tx = pool.begin().await?;
        let saved = if let Some(id) = id {
            db_query(
                "UPDATE node_groups SET name = $2 WHERE tenant_id = sevenboard_tenant_or_null() \
                 AND compat_group_id = $1 RETURNING compat_group_id",
            )
            .bind(id)
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            db_query(
                "INSERT INTO node_groups (tenant_id, name) SELECT sevenboard_tenant_or_null(), $1 \
                 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_group_id",
            )
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await?
        };
        let Some(saved) = saved else {
            return Ok::<_, sqlx_core::Error>(false);
        };
        let compat = saved.get::<i64, _>("compat_group_id");
        server_audit(
            &mut tx,
            admin,
            if id.is_some() {
                "server.group.update"
            } else {
                "server.group.create"
            },
            "node_group",
            compat.to_string(),
            json!({"name": name}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => passport_ok(json!(true)),
        Ok(false) => passport_fail(StatusCode::BAD_REQUEST, "组不存在"),
        Err(_) => unavailable(),
    }
}

/// `POST server/group/drop {id}`
pub(crate) async fn xboard_admin_group_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(id) = body_i64(&map, "id") else {
        return passport_fail(StatusCode::BAD_REQUEST, "组不存在");
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let group = db_query(
            "SELECT id FROM node_groups WHERE tenant_id = sevenboard_tenant_or_null() \
             AND compat_group_id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(group) = group else {
            return Ok::<_, sqlx_core::Error>(Err("组不存在"));
        };
        let uuid = group.get::<Uuid, _>("id");
        let used = db_query(
            "SELECT 1 AS used FROM node_group_memberships WHERE tenant_id = sevenboard_tenant_or_null() \
             AND group_id = $1 LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(&mut *tx)
        .await?;
        if used.is_some() {
            return Ok(Err("该组已被节点所使用，无法删除"));
        }
        db_query("DELETE FROM node_groups WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1")
            .bind(uuid)
            .execute(&mut *tx)
            .await?;
        server_audit(
            &mut tx,
            admin,
            "server.group.drop",
            "node_group",
            id.to_string(),
            json!({}),
        )
        .await?;
        tx.commit().await?;
        Ok(Ok(()))
    }
    .await;
    match result {
        Ok(Ok(())) => passport_ok(json!(true)),
        Ok(Err(message)) => passport_fail(StatusCode::BAD_REQUEST, message),
        Err(_) => unavailable(),
    }
}
