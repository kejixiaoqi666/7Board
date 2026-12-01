use super::*;

#[derive(Debug, Deserialize)]
pub(crate) struct UserAuthRequest {
    pub(crate) email: String,
    pub(crate) password: String,
    pub(crate) email_code: Option<String>,
}

pub(crate) async fn issue_user_session(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<(String, i64), &'static str> {
    let mut raw_token = [0_u8; 32];
    random_fill(&mut raw_token).map_err(|_| "session_generation_failed")?;
    let token = hex_encode(&raw_token);
    let token_hash = Sha256::digest(token.as_bytes()).to_vec();
    let session_id = Uuid::new_v4();
    db_query(
        "INSERT INTO user_sessions (id, user_id, token_hash, expires_at) \
         VALUES ($1, $2, $3, now() + interval '30 days')",
    )
    .bind(session_id)
    .bind(user_id)
    .bind(token_hash)
    .execute(pool)
    .await
    .map_err(|_| "database_unavailable")?;
    Ok((token, 30 * 24 * 60 * 60))
}

pub(crate) async fn require_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    let Some(digest) = bearer_digest(headers) else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "user_auth_required",
        ));
    };
    match db_query(
        "SELECT s.user_id FROM user_sessions s \
         JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() \
           AND u.status > 0 LIMIT 1",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row
            .try_get::<Uuid, _>("user_id")
            .map_err(|_| error_response(StatusCode::UNAUTHORIZED, "user_session_invalid")),
        Ok(None) => Err(error_response(
            StatusCode::UNAUTHORIZED,
            "user_session_invalid",
        )),
        Err(_) => Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "database_unavailable",
        )),
    }
}

pub(crate) fn validate_user_auth(payload: &UserAuthRequest) -> Option<(String, String)> {
    let email = payload.email.trim().to_lowercase();
    let password = payload.password.as_str();
    if email.is_empty()
        || email.len() > 320
        || !email.contains('@')
        || !(8..=128).contains(&password.len())
    {
        return None;
    }
    Some((email, password.to_owned()))
}

pub(crate) async fn user_register(
    State(state): State<AppState>,
    Json(payload): Json<UserAuthRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let Some((email, password)) = validate_user_auth(&payload) else {
        return error_response(StatusCode::BAD_REQUEST, "invalid_registration_fields");
    };
    match setting_flag(pool, "stop_register").await {
        Ok(true) => return error_response(StatusCode::FORBIDDEN, "registration_closed"),
        Ok(false) => {}
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
    let email_verify = match setting_flag(pool, "email_verify").await {
        Ok(flag) => flag,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    if email_verify {
        let code = payload.email_code.as_deref().unwrap_or("").trim();
        if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "email_code_required");
        }
        match consume_email_code(pool, &email, code).await {
            Ok(true) => {}
            Ok(false) => return error_response(StatusCode::BAD_REQUEST, "email_code_invalid"),
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        }
    }
    let exists = db_query("SELECT 1 FROM users WHERE email_normalized = $1 LIMIT 1")
        .bind(&email)
        .fetch_optional(pool)
        .await;
    match exists {
        Ok(Some(_)) => return error_response(StatusCode::CONFLICT, "email_already_registered"),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
        Ok(None) => {}
    }
    let password_hash = match hash(password, DEFAULT_COST) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "password_hash_failed"),
    };
    let user_id = Uuid::new_v4();
    if db_query(
        "INSERT INTO users (id, email, email_normalized, password_hash, metadata) \
         VALUES ($1, $2, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(&email)
    .bind(password_hash)
    .bind(json!({"registered_via": "7board"}))
    .execute(pool)
    .await
    .is_err()
    {
        return error_response(StatusCode::CONFLICT, "registration_rejected");
    }
    if db_query(
        "INSERT INTO node_user_credentials (user_id, credential_uuid) VALUES ($1, $1) \
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .execute(pool)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    let (token, expires_in) = match issue_user_session(pool, user_id).await {
        Ok(value) => value,
        Err(code) => return error_response(StatusCode::SERVICE_UNAVAILABLE, code),
    };
    json_response(
        StatusCode::CREATED,
        json!({"token": token, "token_type": "Bearer", "expires_in": expires_in, "user": {"id": user_id, "email": email}}),
    )
}

pub(crate) async fn user_login(
    State(state): State<AppState>,
    Json(payload): Json<UserAuthRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let Some((email, password)) = validate_user_auth(&payload) else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    };
    let limit_key = format!("login:{email}");
    if attempts_locked(pool, &limit_key).await {
        return too_many_attempts();
    }
    let row = match db_query(
        "SELECT id, password_hash, status FROM users WHERE email_normalized = $1 LIMIT 1",
    )
    .bind(&email)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let Some(row) = row else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    };
    let user_id = row.try_get::<Uuid, _>("id").ok();
    let password_hash = row
        .try_get::<String, _>("password_hash")
        .unwrap_or_default();
    let status = row.try_get::<i16, _>("status").unwrap_or_default();
    let Some(user_id) = user_id else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    };
    if status <= 0 || !verify_password(&password, &password_hash) {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    }
    attempts_clear(pool, &limit_key).await;
    let (token, expires_in) = match issue_user_session(pool, user_id).await {
        Ok(value) => value,
        Err(code) => return error_response(StatusCode::SERVICE_UNAVAILABLE, code),
    };
    let _ = db_query("UPDATE users SET updated_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await;
    json_response(
        StatusCode::OK,
        json!({"token": token, "token_type": "Bearer", "expires_in": expires_in, "user": {"id": user_id, "email": email}}),
    )
}

pub(crate) async fn user_me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let user_id = match require_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match db_query(
        "SELECT id, email, status, is_admin, balance_minor, traffic_limit_bytes, traffic_used_bytes, expires_at::text, metadata \
         FROM users WHERE id = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => {
            let id = row.try_get::<Uuid, _>("id").unwrap_or(user_id);
            let email = row.try_get::<String, _>("email").unwrap_or_default();
            let status = row.try_get::<i16, _>("status").unwrap_or_default();
            let is_admin = row.try_get::<bool, _>("is_admin").unwrap_or(false);
            let balance_minor = row.try_get::<i64, _>("balance_minor").unwrap_or_default();
            let traffic_limit_bytes = row.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default();
            let traffic_used_bytes = row.try_get::<i64, _>("traffic_used_bytes").unwrap_or_default();
            let expires_at = row.try_get::<Option<String>, _>("expires_at").ok().flatten();
            let metadata = row.try_get::<Value, _>("metadata").unwrap_or_else(|_| json!({}));
            json_response(StatusCode::OK, json!({"id": id, "email": email, "status": status, "is_admin": is_admin, "balance_minor": balance_minor, "traffic_limit_bytes": traffic_limit_bytes, "traffic_used_bytes": traffic_used_bytes, "expires_at": expires_at, "metadata": metadata}))
        }
        Ok(None) => error_response(StatusCode::UNAUTHORIZED, "user_session_invalid"),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}

pub(crate) async fn user_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_user(&headers, pool).await {
        return response;
    }
    let Some(digest) = bearer_digest(&headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "user_auth_required");
    };
    match db_query(
        "UPDATE user_sessions SET revoked_at = now() WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(digest)
    .execute(pool)
    .await
    {
        Ok(_) => json_response(StatusCode::OK, json!({"revoked": true})),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}
