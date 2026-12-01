use super::*;
use axum::{
    extract::Request,
    http::{
        Method,
        header::{HOST, ORIGIN},
    },
    middleware::Next,
};
use std::sync::OnceLock;

const FAILURE_LIMIT: i32 = 10;
const FAILURE_WINDOW_SECONDS: i64 = 15 * 60;
/// Counter value stored once the key is already locked; capping it stops
/// repeated probes from growing the stored counter without bound.
const ATTEMPTS_CAP: i32 = FAILURE_LIMIT + 1;

/// Fixed-width digest of the caller-supplied key.  Raw identifiers (user ids,
/// addresses, e-mail) never reach the database, only this SHA-256 digest.
fn key_digest(key: &str) -> Vec<u8> {
    Sha256::digest(key.as_bytes()).to_vec()
}

/// Atomically reserves one attempt for `key` and reports whether the budget is
/// exhausted.  `true` means the caller must refuse without verifying.
///
/// The reservation is a single `INSERT ... ON CONFLICT ... RETURNING attempts`
/// so concurrent processes share one counter and cannot race past the limit.
/// The window is evaluated with the database clock (`now()`); when the stored
/// window has expired the counter restarts at 1, otherwise it increments and is
/// capped so an already-locked key does not overflow.
///
/// Any database error counts as locked (`true`): the check fails closed rather
/// than letting an attempt through when the counter cannot be trusted.
pub(crate) async fn attempts_locked(pool: &PgPool, key: &str) -> bool {
    let result = db_query(
        "INSERT INTO auth_attempts (key_hash, attempts, window_started_at, updated_at) \
         VALUES ($1, 1, now(), now()) \
         ON CONFLICT (tenant_id, key_hash) DO UPDATE SET \
             attempts = CASE \
                 WHEN auth_attempts.window_started_at <= now() - ($2::bigint * interval '1 second') \
                     THEN 1 \
                 ELSE LEAST(auth_attempts.attempts + 1, $3) \
             END, \
             window_started_at = CASE \
                 WHEN auth_attempts.window_started_at <= now() - ($2::bigint * interval '1 second') \
                     THEN now() \
                 ELSE auth_attempts.window_started_at \
             END, \
             updated_at = now() \
         RETURNING attempts",
    )
    .bind(key_digest(key))
    .bind(FAILURE_WINDOW_SECONDS)
    .bind(ATTEMPTS_CAP)
    .fetch_one(pool)
    .await;
    match result {
        Ok(row) => row
            .try_get::<i32, _>("attempts")
            .map(|attempts| attempts > FAILURE_LIMIT)
            .unwrap_or(true),
        Err(_) => true,
    }
}

/// Drops the stored budget for `key` so a successful verification starts from a
/// clean window.  Failures are ignored on purpose: a missing reset must not turn
/// a successful request into an error, and nothing about the key is logged.
pub(crate) async fn attempts_clear(pool: &PgPool, key: &str) {
    let _ = db_query(
        "DELETE FROM auth_attempts \
         WHERE tenant_id = sevenboard_current_tenant() AND key_hash = $1",
    )
    .bind(key_digest(key))
    .execute(pool)
    .await;
}

pub(crate) fn too_many_attempts() -> Response {
    error_response(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts")
}

fn configured_origins() -> &'static HashSet<String> {
    static ORIGINS: OnceLock<HashSet<String>> = OnceLock::new();
    ORIGINS.get_or_init(|| {
        env::var("SEVENBOARD_ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|item| item.trim().trim_end_matches('/').to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect()
    })
}

fn origin_allowed(origin: &str, host: Option<&str>) -> bool {
    let origin = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    if configured_origins().contains(&origin) {
        return true;
    }
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    match (authority, host) {
        (Some(authority), Some(host)) => authority == host.trim().to_ascii_lowercase(),
        _ => false,
    }
}

/// Browsers attach `Origin` to cross-site writes.  A write whose origin is neither
/// this host nor an operator-listed origin is refused.  Non-browser clients (node
/// agents, scripts) send no `Origin` and are unaffected.
pub(crate) async fn origin_guard(request: Request, next: Next) -> Response {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        return next.run(request).await;
    }
    if let Some(origin) = request.headers().get(ORIGIN) {
        let host = request
            .headers()
            .get(HOST)
            .and_then(|value| value.to_str().ok());
        let allowed = origin
            .to_str()
            .map(|origin| origin_allowed(origin, host))
            .unwrap_or(false);
        if !allowed {
            return error_response(StatusCode::FORBIDDEN, "origin_not_allowed");
        }
    }
    next.run(request).await
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChangePasswordRequest {
    pub(crate) old_password: String,
    pub(crate) new_password: String,
}

pub(crate) async fn user_change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<ChangePasswordRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let user_id = match require_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(current_digest) = bearer_digest(&headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "user_auth_required");
    };
    if !(8..=128).contains(&payload.new_password.len())
        || payload.new_password == payload.old_password
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_new_password");
    }
    let key = format!("password:{user_id}");
    if attempts_locked(pool, &key).await {
        return too_many_attempts();
    }
    let stored =
        match db_query("SELECT password_hash FROM users WHERE id = $1 AND status > 0 LIMIT 1")
            .bind(user_id)
            .fetch_optional(pool)
            .await
        {
            Ok(Some(row)) => row
                .try_get::<String, _>("password_hash")
                .unwrap_or_default(),
            Ok(None) => return error_response(StatusCode::UNAUTHORIZED, "user_session_invalid"),
            Err(_) => {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
            }
        };
    if !verify_password(&payload.old_password, &stored) {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    }
    let new_hash = match hash(&payload.new_password, DEFAULT_COST) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "password_hash_failed"),
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let changed = db_query("UPDATE users SET password_hash = $2, updated_at = now() WHERE id = $1")
        .bind(user_id)
        .bind(&new_hash)
        .execute(&mut *tx)
        .await;
    let revoked = match changed {
        Ok(_) => {
            db_query(
                "UPDATE user_sessions SET revoked_at = now() \
                 WHERE user_id = $1 AND revoked_at IS NULL AND token_hash <> $2",
            )
            .bind(user_id)
            .bind(current_digest)
            .execute(&mut *tx)
            .await
        }
        Err(error) => Err(error),
    };
    match revoked {
        Ok(result) => match tx.commit().await {
            Ok(()) => {
                attempts_clear(pool, &key).await;
                json_response(
                    StatusCode::OK,
                    json!({"changed": true, "revoked_sessions": result.rows_affected()}),
                )
            }
            Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
        },
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}
