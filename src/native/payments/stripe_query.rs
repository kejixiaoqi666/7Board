//! Stripe Payment Link lookup (the existing checkout creates no Session/Intent itself).
//! An order-only client_reference_id is payer controlled: it is not sufficient evidence.
//! Resolve the configured Payment Link through Stripe and verify its URL before searching
//! sessions of that link. Legacy attempts are accepted only when uniquely identifiable.
use super::super::outbound::http_get_bearer;
#[cfg(test)]
use super::super::outbound::is_loopback_host;
use super::*;
use std::time::Duration;

const MAX_PAGES: usize = 8;
const MAX_WINDOW: i64 = 31 * 86400;

pub(super) struct QueryAttempt {
    pub(super) id: Uuid,
    pub(super) trade_no: String,
    pub(super) amount: i64,
    pub(super) currency: String,
    pub(super) created: i64,
    pub(super) reference: String,
    pub(super) checkout_url: Option<String>,
}

fn api_base(config: &Value) -> Result<url::Url, PaymentError> {
    let raw = config_text(config, "api_base");
    let base = url::Url::parse(if raw.is_empty() {
        "https://api.stripe.com"
    } else {
        &raw
    })
    .map_err(|_| PaymentError::Misconfigured)?;
    let allowed = base.username().is_empty()
        && base.password().is_none()
        && base.query().is_none()
        && base.fragment().is_none()
        && base.path() == "/"
        && ((base.scheme() == "https"
            && base.host_str() == Some("api.stripe.com")
            && base.port_or_known_default() == Some(443))
            || mock_base(&base));
    allowed.then_some(base).ok_or(PaymentError::Misconfigured)
}

#[cfg(test)]
fn mock_base(base: &url::Url) -> bool {
    base.scheme() == "http" && base.host_str().is_some_and(is_loopback_host)
}
#[cfg(not(test))]
fn mock_base(_: &url::Url) -> bool {
    false
}

pub(super) fn valid_query_config(config: &Value) -> bool {
    (config.get("api_base").is_none() || api_base(config).is_ok())
        && config
            .get("api_secret_ref")
            .is_none_or(|v| v.as_str().is_some_and(valid_secret_ref))
        && config
            .get("payment_link_id")
            .is_none_or(|v| v.as_str().is_some_and(|id| valid_id(id, "plink_")))
}
fn valid_id(id: &str, prefix: &str) -> bool {
    id.starts_with(prefix)
        && id.len() > prefix.len()
        && id.len() <= 255
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn normalized_link(raw: &str) -> Result<String, PaymentError> {
    let mut url = url::Url::parse(raw).map_err(|_| PaymentError::Misconfigured)?;
    if !url.username().is_empty() || url.password().is_some() || !https_or_loopback(raw) {
        return Err(PaymentError::Misconfigured);
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}
async fn get_json(base: &url::Url, path: &str, key: &str) -> Result<Value, PaymentError> {
    let target = base.join(path).map_err(|_| PaymentError::Misconfigured)?;
    let (status, body) = http_get_bearer(target.as_str(), key)
        .await
        .map_err(|code| {
            if code.ends_with("timeout") {
                PaymentError::Timeout
            } else {
                PaymentError::Provider
            }
        })?;
    if status != 200 {
        return Err(PaymentError::Provider);
    }
    serde_json::from_slice(&body).map_err(|_| PaymentError::Malformed)
}

pub(super) struct QueryResult {
    pub(super) payments: Vec<Verified>,
    pub(super) problem: Option<PaymentError>,
}

pub(super) async fn query(
    config: &Value,
    attempt: &QueryAttempt,
    now: i64,
    resolver: SecretResolver<'_>,
    timeout: Duration,
) -> Result<QueryResult, PaymentError> {
    // Evidence survives cancellation of network I/O and later malformed/incomplete pages.
    let mut payments = Vec::new();
    let completed = tokio::time::timeout(
        timeout,
        query_inner(config, attempt, now, resolver, &mut payments),
    )
    .await
    .unwrap_or(Err(PaymentError::Timeout));
    match completed {
        Ok(()) => Ok(QueryResult {
            payments,
            problem: None,
        }),
        Err(error) if !payments.is_empty() => Ok(QueryResult {
            payments,
            problem: Some(error),
        }),
        Err(error) => Err(error),
    }
}
async fn query_inner(
    config: &Value,
    attempt: &QueryAttempt,
    now: i64,
    resolver: SecretResolver<'_>,
    found: &mut Vec<Verified>,
) -> Result<(), PaymentError> {
    let base = api_base(config)?;
    let reference = config_text(config, "api_secret_ref");
    if !valid_secret_ref(&reference) {
        return Err(PaymentError::Misconfigured);
    }
    let key = resolver(&reference).ok_or(PaymentError::Misconfigured)?;
    let link_id = config_text(config, "payment_link_id");
    if !valid_id(&link_id, "plink_") {
        return Err(PaymentError::Misconfigured);
    }
    let link = get_json(&base, &format!("/v1/payment_links/{link_id}"), &key).await?;
    let expected_url = attempt.checkout_url.as_deref().unwrap_or_default();
    if expected_url.is_empty()
        || link.get("id").and_then(Value::as_str) != Some(link_id.as_str())
        || normalized_link(
            link.get("url")
                .and_then(Value::as_str)
                .ok_or(PaymentError::Malformed)?,
        )? != normalized_link(expected_url)?
    {
        return Err(PaymentError::Mismatch);
    }
    let start = attempt.created.saturating_sub(300);
    if start < 0 || now < attempt.created || now.saturating_sub(start) > MAX_WINDOW {
        return Err(PaymentError::Incomplete);
    }
    let mut after = None::<String>;
    let mut cursors = std::collections::HashSet::new();
    // Only fully validated, accurately bound paid sessions enter found.
    for _ in 0..MAX_PAGES {
        let path = {
            let mut params = url::form_urlencoded::Serializer::new(String::new());
            params
                .append_pair("limit", "100")
                .append_pair("payment_link", &link_id)
                .append_pair("created[gte]", &start.to_string())
                .append_pair("created[lte]", &now.to_string());
            if let Some(cursor) = &after {
                params.append_pair("starting_after", cursor);
            }
            format!("/v1/checkout/sessions?{}", params.finish())
        };
        let page = get_json(&base, &path, &key).await?;
        let rows = page
            .get("data")
            .and_then(Value::as_array)
            .filter(|rows| rows.len() <= 100)
            .ok_or(PaymentError::Malformed)?;
        let more = page
            .get("has_more")
            .and_then(Value::as_bool)
            .ok_or(PaymentError::Malformed)?;
        for session in rows {
            let client_ref = session
                .get("client_reference_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if client_ref != attempt.reference {
                continue;
            }
            let (trade, bound) = settlement::reference_parts(client_ref);
            if trade != attempt.trade_no || bound.is_some_and(|id| id != attempt.id) {
                return Err(PaymentError::Mismatch);
            }
            if session.get("payment_link").and_then(Value::as_str) != Some(link_id.as_str()) {
                return Err(PaymentError::Mismatch);
            }
            let created = session
                .get("created")
                .and_then(Value::as_i64)
                .ok_or(PaymentError::Malformed)?;
            if !(start..=now).contains(&created) {
                return Err(PaymentError::Mismatch);
            }
            if session.get("payment_status").and_then(Value::as_str) != Some("paid") {
                continue;
            }
            if session.get("status").and_then(Value::as_str) != Some("complete")
                || session.get("mode").and_then(Value::as_str) != Some("payment")
                || session.get("amount_total").and_then(Value::as_i64) != Some(attempt.amount)
                || !session
                    .get("currency")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.eq_ignore_ascii_case(&attempt.currency))
            {
                return Err(PaymentError::Mismatch);
            }
            let callback = session
                .get("payment_intent")
                .and_then(Value::as_str)
                .filter(|id| valid_id(id, "pi_"))
                .ok_or(PaymentError::Malformed)?;
            if found.iter().any(|old| old.callback_no == callback) {
                continue;
            }
            found.push(Verified {
                trade_no: client_ref.to_owned(),
                callback_no: callback.to_owned(),
                amount_minor: attempt.amount,
                currency: attempt.currency.clone(),
                event_id: None,
            });
        }
        if !more {
            return Ok(());
        }
        let cursor = rows
            .last()
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .filter(|id| valid_id(id, "cs_"))
            .ok_or(PaymentError::Malformed)?
            .to_owned();
        if !cursors.insert(cursor.clone()) {
            return Err(PaymentError::Incomplete);
        }
        after = Some(cursor);
    }
    // Even a matching payment cannot justify ignoring another paid/mismatching session later.
    Err(PaymentError::Incomplete)
}
