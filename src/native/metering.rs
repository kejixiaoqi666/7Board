use super::*;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct TrafficRecordRequest {
    pub(crate) user_id: Uuid,
    #[serde(default)]
    pub(crate) bytes_up: u64,
    #[serde(default)]
    pub(crate) bytes_down: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct TrafficBatchRequest {
    #[serde(default)]
    pub(crate) batch_id: Option<Uuid>,
    pub(crate) logical_id: Uuid,
    pub(crate) member_id: Uuid,
    #[serde(default, skip_serializing)]
    pub(crate) member_key: Option<String>,
    pub(crate) node_epoch: Uuid,
    pub(crate) first_sequence: i64,
    #[serde(default)]
    pub(crate) last_sequence: Option<i64>,
    pub(crate) records: Vec<TrafficRecordRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyTrafficBatchRequest {
    pub(crate) token: String,
    pub(crate) node_id: i64,
    #[serde(default)]
    pub(crate) machine_id: Option<i64>,
    pub(crate) node_epoch: Uuid,
    pub(crate) batch_id: Uuid,
    pub(crate) sequence: i64,
    pub(crate) records: Vec<LegacyTrafficRecord>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyTrafficRecord {
    pub(crate) user_id: i64,
    pub(crate) bytes_up: u64,
    pub(crate) bytes_down: u64,
}

pub(crate) fn traffic_record_totals(
    records: &[TrafficRecordRequest],
) -> Result<(i64, i64), &'static str> {
    let mut users = HashSet::with_capacity(records.len());
    let mut total_up = 0_i64;
    let mut total_down = 0_i64;
    for record in records {
        let (Ok(up), Ok(down)) = (
            i64::try_from(record.bytes_up),
            i64::try_from(record.bytes_down),
        ) else {
            return Err("traffic_total_too_large");
        };
        if !users.insert(record.user_id) {
            return Err("invalid_traffic_records");
        }
        let (Some(up_total), Some(down_total)) =
            (total_up.checked_add(up), total_down.checked_add(down))
        else {
            return Err("traffic_total_too_large");
        };
        if up.checked_add(down).is_none() {
            return Err("traffic_total_too_large");
        }
        total_up = up_total;
        total_down = down_total;
    }
    Ok((total_up, total_down))
}

pub(crate) async fn traffic_batch(
    State(state): State<AppState>,
    Json(payload): Json<TrafficBatchRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if payload
        .member_key
        .as_deref()
        .is_none_or(|key| !bounded_text(key, 160))
    {
        return error_response(StatusCode::UNAUTHORIZED, "node_member_unauthorized");
    }
    persist_traffic_batch(pool, payload).await
}

pub(crate) async fn admin_traffic_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TrafficBatchRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if require_admin(&headers, pool).await.is_err() {
        return error_response(StatusCode::UNAUTHORIZED, "admin_auth_required");
    }
    persist_traffic_batch(pool, payload).await
}

pub(crate) async fn legacy_traffic_batch(
    State(state): State<AppState>,
    Json(payload): Json<LegacyTrafficBatchRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if payload.sequence <= 0 || payload.records.is_empty() || payload.records.len() > 1_024 {
        return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_batch");
    }
    let auth = LegacyNodeAuth {
        token: Some(payload.token),
        node_id: Some(payload.node_id),
        machine_id: payload.machine_id,
        node_type: None,
    };
    if auth.machine_id.is_none() {
        return error_response(StatusCode::BAD_REQUEST, "machine_id_required");
    }
    let member = match legacy_member(pool, &auth).await {
        Ok(member) => member,
        Err("database_unavailable") => {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
        Err(_) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
    };
    let (Ok(member_id), Ok(logical_id)) = (
        member.try_get::<Uuid, _>("id"),
        member.try_get::<Uuid, _>("logical_node_id"),
    ) else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
    };
    let mut ids = HashSet::new();
    for record in &payload.records {
        if record.user_id <= 0 || !ids.insert(record.user_id) {
            return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_records");
        }
    }
    let payload_hash = match serde_json::to_vec(&payload.records) {
        Ok(bytes) => Sha256::digest(bytes).to_vec(),
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_payload"),
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let digest = legacy_digest(&auth).expect("member authenticated");
    let locked = db_query(concat!(
        "SELECT 1 FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE m.id = $1 AND n.id = $2 AND n.compat_node_id = $3 \
           AND m.compat_machine_id = $4 AND m.report_token_hash = $5 \
           AND m.status <> 'disabled' AND n.enabled AND m.traffic_mode = 'batch_v1' ",
        machine_member_guard!(),
        "FOR UPDATE OF m FOR SHARE OF n"
    ))
    .bind(member_id)
    .bind(logical_id)
    .bind(payload.node_id)
    .bind(payload.machine_id)
    .bind(digest)
    .fetch_optional(&mut *tx)
    .await;
    match locked {
        Ok(Some(_)) => {}
        Ok(None) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
    let existing = db_query(
        "SELECT id, payload_sha256, total_up, total_down, user_count FROM traffic_batches \
         WHERE node_member_id = $1 AND node_epoch = $2 AND first_sequence = $3",
    )
    .bind(member_id)
    .bind(payload.node_epoch)
    .bind(payload.sequence)
    .fetch_optional(&mut *tx)
    .await;
    match existing {
        Ok(Some(row)) => {
            if row.try_get::<Vec<u8>, _>("payload_sha256").ok() != Some(payload_hash)
                || row.try_get::<Uuid, _>("id").ok() != Some(payload.batch_id)
            {
                return error_response(StatusCode::CONFLICT, "traffic_batch_replay_mismatch");
            }
            return json_response(
                StatusCode::OK,
                json!({
                    "batch_id": row.try_get::<Uuid, _>("id").unwrap_or(payload.batch_id),
                    "logical_id": logical_id,
                    "member_id": member_id,
                    "duplicate": true,
                    "accepted_records": row.try_get::<i32, _>("user_count").unwrap_or(0),
                    "upload_bytes": row.try_get::<i64, _>("total_up").unwrap_or(0),
                    "download_bytes": row.try_get::<i64, _>("total_down").unwrap_or(0),
                }),
            );
        }
        Ok(None) => {}
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
    let mut records = Vec::with_capacity(payload.records.len());
    let mut ordered = payload.records;
    ordered.sort_by_key(|record| record.user_id);
    for record in ordered {
        let user = db_query(
            "SELECT u.id FROM users u WHERE u.compat_user_id = $1 AND u.status > 0 \
             AND (u.expires_at IS NULL OR u.expires_at > now()) \
             AND (NOT EXISTS (SELECT 1 FROM node_user_bindings WHERE logical_node_id = $2) \
                  OR EXISTS (SELECT 1 FROM node_user_bindings b WHERE b.logical_node_id = $2 \
                             AND b.user_id = u.id AND b.enabled)) \
             LIMIT 1",
        )
        .bind(record.user_id)
        .bind(logical_id)
        .fetch_optional(&mut *tx)
        .await;
        let user_id = match user {
            Ok(Some(row)) => match row.try_get::<Uuid, _>("id") {
                Ok(id) => id,
                Err(_) => {
                    return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
                }
            },
            Ok(None) => {
                if tx.rollback().await.is_err() {
                    return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
                }
                return json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": "traffic_user_unknown",
                        "applied": false,
                        "batch_id": payload.batch_id,
                        "node_epoch": payload.node_epoch,
                        "sequence": payload.sequence,
                    }),
                );
            }
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        };
        records.push(TrafficRecordRequest {
            user_id,
            bytes_up: record.bytes_up,
            bytes_down: record.bytes_down,
        });
    }
    let result = persist_traffic_batch_in_tx(
        &mut tx,
        TrafficBatchRequest {
            batch_id: Some(payload.batch_id),
            logical_id,
            member_id,
            member_key: None,
            node_epoch: payload.node_epoch,
            first_sequence: payload.sequence,
            last_sequence: Some(payload.sequence),
            records,
        },
        payload_hash,
    )
    .await;
    if result.status().is_success() && tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    result
}

pub(crate) async fn persist_traffic_batch(pool: &PgPool, payload: TrafficBatchRequest) -> Response {
    if payload.first_sequence < 0
        || payload.records.is_empty()
        || payload.records.len() > 1_024
        || payload
            .last_sequence
            .is_some_and(|value| value < payload.first_sequence)
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_batch");
    }
    let last_sequence = payload.last_sequence.unwrap_or(payload.first_sequence);
    if last_sequence != payload.first_sequence {
        return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_sequence");
    }
    if let Err(code) = traffic_record_totals(&payload.records) {
        return error_response(StatusCode::BAD_REQUEST, code);
    }
    let payload_bytes = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_payload"),
    };
    let payload_hash = Sha256::digest(&payload_bytes).to_vec();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let result = persist_traffic_batch_in_tx(&mut tx, payload, payload_hash).await;
    if result.status().is_success() && tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    result
}

pub(crate) async fn persist_traffic_batch_in_tx(
    tx: &mut sqlx_postgres::PgConnection,
    payload: TrafficBatchRequest,
    payload_hash: Vec<u8>,
) -> Response {
    let last_sequence = payload.last_sequence.unwrap_or(payload.first_sequence);
    let (total_up, total_down) = match traffic_record_totals(&payload.records) {
        Ok(totals) => totals,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let batch_id = payload.batch_id.unwrap_or_else(Uuid::new_v4);
    let payload_value = match serde_json::to_value(&payload) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid_traffic_payload"),
    };
    let member = db_query(
        "SELECT m.logical_node_id, m.report_token_hash, m.status, m.traffic_mode, n.enabled \
         FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE m.id = $1 FOR UPDATE OF m FOR SHARE OF n",
    )
    .bind(payload.member_id)
    .fetch_optional(&mut *tx)
    .await;
    let Some(member) = (match member {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }) else {
        return error_response(StatusCode::NOT_FOUND, "node_member_not_found");
    };
    if member.try_get::<Uuid, _>("logical_node_id").ok() != Some(payload.logical_id) {
        return error_response(StatusCode::CONFLICT, "node_member_logical_mismatch");
    }
    if member.try_get::<String, _>("status").ok().as_deref() == Some("disabled")
        || member.try_get::<bool, _>("enabled").ok() != Some(true)
        || member.try_get::<String, _>("traffic_mode").ok().as_deref() != Some("batch_v1")
    {
        return error_response(StatusCode::UNAUTHORIZED, "node_member_unauthorized");
    }
    if let Some(key) = payload.member_key.as_deref()
        && member.try_get::<Vec<u8>, _>("report_token_hash").ok()
            != Some(Sha256::digest(key.as_bytes()).to_vec())
    {
        return error_response(StatusCode::UNAUTHORIZED, "node_member_unauthorized");
    }
    let existing = db_query(
        "SELECT id, last_sequence, payload_sha256, total_up, total_down, user_count \
         FROM traffic_batches WHERE node_member_id = $1 AND node_epoch = $2 AND first_sequence = $3 \
         FOR UPDATE",
    )
    .bind(payload.member_id)
    .bind(payload.node_epoch)
    .bind(payload.first_sequence)
    .fetch_optional(&mut *tx)
    .await;
    let existing = match existing {
        Ok(row) => row,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    if let Some(row) = existing {
        let existing_hash = row
            .try_get::<Vec<u8>, _>("payload_sha256")
            .unwrap_or_default();
        if existing_hash != payload_hash
            || row.try_get::<i64, _>("last_sequence").ok() != Some(last_sequence)
            || payload
                .batch_id
                .is_some_and(|id| row.try_get::<Uuid, _>("id").ok() != Some(id))
        {
            return error_response(StatusCode::CONFLICT, "traffic_batch_replay_mismatch");
        }
        let existing_id = row.try_get::<Uuid, _>("id").unwrap_or(batch_id);
        return json_response(
            StatusCode::OK,
            json!({
                "batch_id": existing_id,
                "logical_id": payload.logical_id,
                "member_id": payload.member_id,
                "duplicate": true,
                "accepted_records": row.try_get::<i32, _>("user_count").unwrap_or(0),
                "upload_bytes": row.try_get::<i64, _>("total_up").unwrap_or(0),
                "download_bytes": row.try_get::<i64, _>("total_down").unwrap_or(0),
            }),
        );
    }
    let mut ordered_users = payload
        .records
        .iter()
        .map(|record| record.user_id)
        .collect::<Vec<_>>();
    ordered_users.sort_unstable();
    for user_id in ordered_users {
        let authorized = db_query(
            "SELECT 1 FROM users u WHERE u.id = $1 AND u.status > 0 \
                 AND (u.expires_at IS NULL OR u.expires_at > now()) \
                 AND (NOT EXISTS (SELECT 1 FROM node_user_bindings WHERE logical_node_id = $2) \
                      OR EXISTS (SELECT 1 FROM node_user_bindings b WHERE b.logical_node_id = $2 \
                                 AND b.user_id = u.id AND b.enabled)) LIMIT 1 FOR NO KEY UPDATE OF u",
        )
        .bind(user_id)
        .bind(payload.logical_id)
        .fetch_optional(&mut *tx)
        .await;
        match authorized {
            Ok(Some(_)) => {}
            Ok(None) => {
                return error_response(StatusCode::UNPROCESSABLE_ENTITY, "traffic_user_unknown");
            }
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        }
    }
    let inserted = db_query(
        "INSERT INTO traffic_batches (id, node_member_id, node_epoch, first_sequence, last_sequence, payload_sha256, total_up, total_down, user_count, payload) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (node_member_id, node_epoch, first_sequence) DO NOTHING",
    )
    .bind(batch_id)
    .bind(payload.member_id)
    .bind(payload.node_epoch)
    .bind(payload.first_sequence)
    .bind(last_sequence)
    .bind(&payload_hash)
    .bind(total_up)
    .bind(total_down)
    .bind(i32::try_from(payload.records.len()).unwrap_or(i32::MAX))
    .bind(payload_value)
    .execute(&mut *tx)
    .await;
    let inserted = match inserted {
        Ok(result) => result,
        Err(_) => return error_response(StatusCode::CONFLICT, "traffic_batch_rejected"),
    };
    if inserted.rows_affected() == 0 {
        let existing = db_query(
            "SELECT id, last_sequence, payload_sha256, total_up, total_down, user_count \
             FROM traffic_batches WHERE node_member_id = $1 AND node_epoch = $2 AND first_sequence = $3",
        )
        .bind(payload.member_id)
        .bind(payload.node_epoch)
        .bind(payload.first_sequence)
        .fetch_optional(&mut *tx)
        .await;
        let row = match existing {
            Ok(Some(row)) => row,
            Ok(None) => return error_response(StatusCode::CONFLICT, "traffic_batch_rejected"),
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        };
        if row.try_get::<Vec<u8>, _>("payload_sha256").ok() != Some(payload_hash)
            || row.try_get::<i64, _>("last_sequence").ok() != Some(last_sequence)
            || payload
                .batch_id
                .is_some_and(|id| row.try_get::<Uuid, _>("id").ok() != Some(id))
        {
            return error_response(StatusCode::CONFLICT, "traffic_batch_replay_mismatch");
        }
        return json_response(
            StatusCode::OK,
            json!({
                "batch_id": row.try_get::<Uuid, _>("id").unwrap_or(batch_id),
                "logical_id": payload.logical_id,
                "member_id": payload.member_id,
                "duplicate": true,
                "accepted_records": row.try_get::<i32, _>("user_count").unwrap_or(0),
                "upload_bytes": row.try_get::<i64, _>("total_up").unwrap_or(0),
                "download_bytes": row.try_get::<i64, _>("total_down").unwrap_or(0),
            }),
        );
    }
    for record in &payload.records {
        let bytes_up = i64::try_from(record.bytes_up).expect("record validated");
        let bytes_down = i64::try_from(record.bytes_down).expect("record validated");
        if db_query(
            "INSERT INTO traffic_ledger_entries (batch_id, user_id, bytes_up, bytes_down) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(batch_id)
        .bind(record.user_id)
        .bind(bytes_up)
        .bind(bytes_down)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "traffic_user_unknown");
        }
        let updated = db_query(
            "UPDATE users SET traffic_used_bytes = traffic_used_bytes + $1, \
                 traffic_up_bytes = traffic_up_bytes + $3, traffic_down_bytes = traffic_down_bytes + $4, \
                 updated_at = now() WHERE id = $2",
        )
        .bind(bytes_up + bytes_down)
        .bind(record.user_id)
        .bind(bytes_up)
        .bind(bytes_down)
        .execute(&mut *tx)
        .await;
        if !matches!(updated, Ok(result) if result.rows_affected() == 1) {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "traffic_user_unknown");
        }
    }
    if db_query(
        "UPDATE node_members SET status = 'online', last_seen_at = now(), lease_expires_at = now() + interval '90 seconds', updated_at = now() WHERE id = $1",
    )
    .bind(payload.member_id)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::CREATED,
        json!({
            "batch_id": batch_id,
            "logical_id": payload.logical_id,
            "member_id": payload.member_id,
            "duplicate": false,
            "accepted_records": payload.records.len(),
            "upload_bytes": total_up,
            "download_bytes": total_down,
            "first_sequence": payload.first_sequence,
            "last_sequence": last_sequence,
        }),
    )
}
