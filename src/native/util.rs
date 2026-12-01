use super::*;

pub(crate) fn database_error_kind(error: &SqlxError) -> String {
    match error {
        SqlxError::Database(_) => "database_query_failed".to_owned(),
        SqlxError::PoolTimedOut => "database_pool_timeout".to_owned(),
        SqlxError::PoolClosed => "database_pool_closed".to_owned(),
        SqlxError::Io(_) => "database_io_failed".to_owned(),
        SqlxError::Tls(_) => "database_tls_failed".to_owned(),
        _ => "database_unavailable".to_owned(),
    }
}

pub(crate) fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(CONTENT_TYPE, "application/json; charset=utf-8")],
        value.to_string(),
    )
        .into_response()
}

pub(crate) fn error_response(status: StatusCode, code: &'static str) -> Response {
    json_response(status, json!({ "error": code }))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .filter(|token| !token.is_empty())
}

pub(crate) fn bearer_digest(headers: &HeaderMap) -> Option<Vec<u8>> {
    Some(Sha256::digest(bearer_token(headers)?.as_bytes()).to_vec())
}

pub(crate) fn verify_password(password: &str, encoded: &str) -> bool {
    // PHP's bcrypt implementation commonly emits $2y$ while Rust bcrypt
    // implementations standardize on $2b$. They share the same algorithm;
    // normalize only the prefix and never log or return the hash.
    let normalized = encoded
        .strip_prefix("$2y$")
        .map_or_else(|| encoded.to_owned(), |rest| format!("$2b${rest}"));
    verify(password, &normalized).unwrap_or(false)
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

pub(crate) fn i64_field(row: &PgRow, name: &str) -> i64 {
    row.try_get::<i64, _>(name).unwrap_or_default()
}

pub(crate) fn optional_text_field(row: &PgRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

pub(crate) fn bounded_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

pub(crate) fn bounded_json(value: &Value, max_bytes: usize) -> bool {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len() <= max_bytes)
        .unwrap_or(false)
}

pub(crate) fn node_report_key_valid(headers: &HeaderMap) -> bool {
    let Ok(expected) = env::var("SEVENBOARD_NODE_REPORT_KEY") else {
        return false;
    };
    if expected.is_empty() {
        return false;
    }
    let Some(provided) = headers
        .get("x-7node-report-key")
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    Sha256::digest(expected.as_bytes()) == Sha256::digest(provided.as_bytes())
}
