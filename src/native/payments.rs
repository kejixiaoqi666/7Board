//! Payment gateway drivers and the checkout / notify glue around `commerce::act_order`.
//!
//! Drivers are pure: they build a payment instruction (`pay`) and authenticate an inbound
//! gateway notification (`verify_notify`) without touching the database or network, so they are
//! unit-testable on any machine. The database parts (`create_checkout`, `process_notification`)
//! only create `payment_attempts` rows and settle orders through the idempotent
//! `act_order(.., "paid", ..)`; no order state machine lives here.
//!
//! Drivers:
//!   * `Manual`  - offline/bank transfer. Creates a pending attempt and shows instructions; it
//!     never verifies a notification, so settlement is always an explicit admin action.
//!   * `EPay`    - upstream `plugins-core/Epay`: MD5 over the key-sorted `k=v&..` string plus the
//!     merchant key. Notifications must carry `trade_status=TRADE_SUCCESS`, the merchant `pid`
//!     and a `money` that equals the attempt amount.
//!   * `Stripe`  - `Stripe-Signature: t=<ts>,v1=<hex>` HMAC-SHA256 over `"<ts>.<raw body>"`, with
//!     a tolerance window and an event-id replay guard. No network call is made; `pay` returns a
//!     configured hosted checkout / payment-link URL carrying `client_reference_id`.
//!
//! Secrets: `payments.config` stores only `secret_ref` (`env:SEVENBOARD_PAY_*` or
//! `file:/absolute/path`); the value is resolved at use time and never persisted or logged.
//! Responses to gateways never reveal why a notification was rejected.
//!
//! Admin API divergences from upstream `V2/Admin/PaymentController`: `getPaymentMethods` lists the
//! native drivers instead of plugin names; `getPaymentForm` keeps the upstream keyed shape
//! (`type,label,placeholder,description,value,options`) but replaces the plaintext key field with
//! `secret_ref` whose value is never echoed (`configured` flags presence); every admin write is
//! audited in the same transaction; dropping a payment that already has attempts is refused.
use super::*;
use axum::{body::Bytes, extract::RawQuery};
use hmac::{Hmac, Mac};
use md5::Md5;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Mutex, OnceLock},
};

use super::commerce::act_order;

#[path = "payments/anomalies.rs"]
mod anomalies;
#[path = "payments/reconcile.rs"]
pub(crate) mod reconcile;
#[path = "payments/settlement.rs"]
mod settlement;
#[path = "payments/stripe_query.rs"]
mod stripe_query;

pub(crate) const DEFAULT_CURRENCY: &str = "CNY";
const DEFAULT_TOLERANCE_SECS: i64 = 300;
const MAX_BODY: usize = 64 * 1024;
const MAX_SECRET_FILE: u64 = 4096;
const REPLAY_CAPACITY: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaymentError {
    /// Gateway missing, disabled, or of a different driver than the route claims.
    Unavailable,
    /// Config or secret reference is unusable.
    Misconfigured,
    BadSignature,
    Stale,
    /// A previously accepted event id arrived again.
    Replay,
    Malformed,
    /// Amount, currency, pid or attempt did not match.
    Mismatch,
    /// This driver never confirms payments automatically.
    Unsupported,
    OrderNotFound,
    Settlement,
    Timeout,
    Provider,
    Incomplete,
    Database,
}

impl PaymentError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Misconfigured => "misconfigured",
            Self::BadSignature => "bad_signature",
            Self::Stale => "stale",
            Self::Replay => "replay",
            Self::Malformed => "malformed",
            Self::Mismatch => "mismatch",
            Self::Unsupported => "unsupported",
            Self::OrderNotFound => "order_not_found",
            Self::Settlement => "settlement",
            Self::Timeout => "timeout",
            Self::Provider => "provider_error",
            Self::Incomplete => "incomplete",
            Self::Database => "database",
        }
    }
}

impl From<SqlxError> for PaymentError {
    fn from(_: SqlxError) -> Self {
        Self::Database
    }
}

// ---------------------------------------------------------------------------------------------
// primitives
// ---------------------------------------------------------------------------------------------

/// Length-independent-timing comparison: always walks the longer input.
pub(crate) fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

fn md5_hex(input: &str) -> String {
    hex_encode(&Md5::digest(input.as_bytes()))
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message);
    hex_encode(&mac.finalize().into_bytes())
}

/// PHP `stripslashes`: `\x` -> `x`, `\\` -> `\`, trailing lone `\` dropped.
fn stripslashes(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                output.push(next);
            }
        } else {
            output.push(c);
        }
    }
    output
}

/// Parses `12`, `12.5`, `12.50` into minor units without floating point.
pub(crate) fn parse_money_minor(raw: &str) -> Option<i64> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || whole.len() > 13 || !digits(whole) || !digits(fraction) {
        return None;
    }
    let (kept, extra) = fraction.split_at(fraction.len().min(2));
    if extra.bytes().any(|b| b != b'0') {
        return None;
    }
    let cents = match kept.len() {
        0 => 0,
        1 => kept.parse::<i64>().ok()? * 10,
        _ => kept.parse::<i64>().ok()?,
    };
    whole
        .parse::<i64>()
        .ok()?
        .checked_mul(100)?
        .checked_add(cents)
}

/// Inverse of [`parse_money_minor`] in the shape PHP prints `minor / 100` (`10`, `10.5`, `10.25`).
pub(crate) fn format_money_minor(minor: i64) -> String {
    let (whole, rest) = (minor / 100, minor % 100);
    match rest {
        0 => whole.to_string(),
        r if r % 10 == 0 => format!("{whole}.{}", r / 10),
        r => format!("{whole}.{r:02}"),
    }
}

/// 本轮前既有公式沿上游round(total * percent / 100 + fixed)四舍五入，比例存千分之一百分比。
/// 已知与CLAUDE百分比向下取整硬约定冲突；1.6仅管理展示复用，未修改既有结算公式，
/// 不把此冲突当作获准豁免，支付结算修正需监督者另行限定范围并回归。
pub(crate) fn handling_fee_minor(total: i64, fixed: i64, percent_milli: i32) -> i64 {
    let variable = (i128::from(total) * i128::from(percent_milli) + 50_000) / 100_000;
    i64::try_from(variable)
        .unwrap_or(i64::MAX)
        .saturating_add(fixed)
}

/// Resolves `env:SEVENBOARD_PAY_*` or `file:/abs/path`. Anything else is refused so a config row
/// can neither smuggle a plaintext secret nor read arbitrary environment variables.
// 管理保存与运行解析共用引用语法，仅校验不读取秘密；file范围沿既有绝对路径规则。
pub(crate) fn valid_secret_ref(reference: &str) -> bool {
    match reference.split_once(':') {
        Some(("env", name)) => {
            name.starts_with("SEVENBOARD_PAY_")
                && name.len() <= 96
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        }
        Some(("file", path)) => std::path::Path::new(path).is_absolute(),
        _ => false,
    }
}
pub(crate) fn resolve_secret_ref(reference: &str) -> Option<String> {
    if !valid_secret_ref(reference) {
        return None;
    }
    let value = match reference.split_once(':') {
        Some(("env", name)) => env::var(name).ok()?,
        Some(("file", path)) => {
            let path = std::path::Path::new(path);
            if !path.is_absolute() || std::fs::metadata(path).ok()?.len() > MAX_SECRET_FILE {
                return None;
            }
            std::fs::read_to_string(path).ok()?
        }
        _ => return None,
    };
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

pub(crate) type SecretResolver<'a> = &'a (dyn Fn(&str) -> Option<String> + Send + Sync);

// ---------------------------------------------------------------------------------------------
// replay guard
// ---------------------------------------------------------------------------------------------

/// Remembers accepted event ids until their timestamp can no longer pass the tolerance window.
#[derive(Default)]
pub(crate) struct ReplayGuard {
    seen: Mutex<HashMap<String, i64>>,
}

impl ReplayGuard {
    pub(crate) fn is_seen(&self, id: &str, now: i64) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            // A poisoned lock must fail closed.
            return true;
        };
        seen.retain(|_, expires| *expires > now);
        seen.contains_key(id)
    }

    /// Call only after the event was fully processed, so a failed attempt can be retried.
    pub(crate) fn remember(&self, id: &str, expires_at: i64) {
        if let Ok(mut seen) = self.seen.lock() {
            let oldest = seen
                .iter()
                .min_by_key(|(_, expires)| **expires)
                .map(|(key, _)| key.clone())
                .filter(|_| seen.len() >= REPLAY_CAPACITY);
            if let Some(oldest) = oldest {
                seen.remove(&oldest);
            }
            seen.insert(id.to_owned(), expires_at);
        }
    }
}

fn global_replay_guard() -> &'static ReplayGuard {
    static GUARD: OnceLock<ReplayGuard> = OnceLock::new();
    GUARD.get_or_init(ReplayGuard::default)
}

// ---------------------------------------------------------------------------------------------
// driver abstraction
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct PayRequest {
    pub(crate) trade_no: String,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    pub(crate) notify_url: String,
    pub(crate) return_url: String,
}

/// Upstream `{type, data}`: 0 = QR/text payload, 1 = redirect URL, -1 = already settled.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PayResponse {
    pub(crate) kind: i64,
    pub(crate) data: Value,
}

/// Raw inbound notification: merged query + form fields, untouched body and signature header.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notification {
    pub(crate) params: BTreeMap<String, String>,
    pub(crate) body: Vec<u8>,
    pub(crate) signature_header: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Verified {
    pub(crate) trade_no: String,
    pub(crate) callback_no: String,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    /// Present for drivers with unique event ids; committed to the replay guard after success.
    pub(crate) event_id: Option<String>,
}

pub(crate) trait PaymentDriver: Send + Sync {
    fn name(&self) -> &'static str;
    fn pay(&self, request: &PayRequest) -> Result<PayResponse, PaymentError>;
    fn verify_notify(
        &self,
        notification: &Notification,
        now: i64,
    ) -> Result<Verified, PaymentError>;
    /// Remembers an event after successful processing (no-op for drivers without event ids).
    fn commit_event(&self, _verified: &Verified, _now: i64) {}
}

fn config_text(config: &Value, key: &str) -> String {
    config
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn config_currency(config: &Value) -> Result<String, PaymentError> {
    let raw = config_text(config, "currency");
    let currency = if raw.is_empty() {
        DEFAULT_CURRENCY.to_owned()
    } else {
        raw.to_ascii_uppercase()
    };
    if currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(currency)
    } else {
        Err(PaymentError::Misconfigured)
    }
}

fn config_secret(config: &Value, resolver: SecretResolver<'_>) -> Result<String, PaymentError> {
    resolver(&config_text(config, "secret_ref")).ok_or(PaymentError::Misconfigured)
}

fn https_or_loopback(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "https"
            || (parsed.scheme() == "http"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    })
}

/// Builds the driver for a `payments` row. `driver` is matched exactly (case-insensitive).
pub(crate) fn build_driver(
    driver: &str,
    config: &Value,
    resolver: SecretResolver<'_>,
) -> Result<Box<dyn PaymentDriver>, PaymentError> {
    match driver.to_ascii_lowercase().as_str() {
        "manual" => Ok(Box::new(ManualDriver {
            instructions: config_text(config, "instructions"),
            currency: config_currency(config)?,
            fixture_callback: manual_fixture_enabled(),
        })),
        "epay" => {
            let url = config_text(config, "url").trim_end_matches('/').to_owned();
            let pid = config_text(config, "pid");
            if !https_or_loopback(&url) || pid.is_empty() {
                return Err(PaymentError::Misconfigured);
            }
            Ok(Box::new(EPayDriver {
                url,
                pid,
                key: config_secret(config, resolver)?,
                pay_type: config_text(config, "type"),
                currency: config_currency(config)?,
            }))
        }
        "stripe" => {
            let checkout_url = config_text(config, "checkout_url");
            if !https_or_loopback(&checkout_url) {
                return Err(PaymentError::Misconfigured);
            }
            let tolerance = config
                .get("tolerance_secs")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_TOLERANCE_SECS)
                .clamp(30, 3600);
            Ok(Box::new(StripeDriver {
                secret: config_secret(config, resolver)?,
                checkout_url,
                currency: config_currency(config)?,
                tolerance_secs: tolerance,
                guard: global_replay_guard(),
            }))
        }
        _ => Err(PaymentError::Unavailable),
    }
}

// ----- Manual --------------------------------------------------------------------------------

/// The isolated acceptance stack sets `SEVENBOARD_ACCEPT_MANUAL_CALLBACK=1` on its own process so a
/// controlled gateway callback can settle a Manual attempt. Nothing in `payments.config` can turn
/// this on, so a database row alone can never make an unauthenticated callback settle an order;
/// production never sets the variable and Manual settlement stays an explicit admin action.
pub(crate) fn manual_fixture_enabled() -> bool {
    env::var("SEVENBOARD_ACCEPT_MANUAL_CALLBACK").is_ok_and(|value| value == "1")
}

pub(crate) struct ManualDriver {
    pub(crate) instructions: String,
    pub(crate) currency: String,
    pub(crate) fixture_callback: bool,
}

impl PaymentDriver for ManualDriver {
    fn name(&self) -> &'static str {
        "Manual"
    }

    fn pay(&self, request: &PayRequest) -> Result<PayResponse, PaymentError> {
        let text = if self.instructions.is_empty() {
            format!(
                "{} {}",
                request.trade_no,
                format_money_minor(request.amount_minor)
            )
        } else {
            self.instructions.clone()
        };
        Ok(PayResponse {
            kind: 0,
            data: json!(text),
        })
    }

    fn verify_notify(&self, notification: &Notification, _: i64) -> Result<Verified, PaymentError> {
        // Only the env-gated isolated acceptance fixture may verify a callback; Manual never does.
        if !self.fixture_callback || notification.signature_header.is_some() {
            return Err(PaymentError::Unsupported);
        }
        let trade_no = notification
            .params
            .get("trade_no")
            .cloned()
            .unwrap_or_default();
        let callback_no = notification
            .params
            .get("callback_no")
            .cloned()
            .unwrap_or_default();
        let currency = notification
            .params
            .get("currency")
            .map(|value| value.trim().to_ascii_uppercase())
            .unwrap_or_default();
        let amount_minor = notification
            .params
            .get("amount")
            .and_then(|value| parse_money_minor(value.trim()))
            .ok_or(PaymentError::Malformed)?;
        if trade_no.is_empty()
            || callback_no.is_empty()
            || currency != self.currency
            || amount_minor <= 0
        {
            return Err(PaymentError::Mismatch);
        }
        Ok(Verified {
            trade_no,
            callback_no,
            amount_minor,
            currency,
            event_id: None,
        })
    }
}

// ----- EPay ----------------------------------------------------------------------------------

pub(crate) struct EPayDriver {
    url: String,
    pid: String,
    key: String,
    pay_type: String,
    currency: String,
}

/// `ksort` + `k=v&..` (values raw, as `urldecode(http_build_query())` yields) + key, hashed.
fn epay_sign(params: &BTreeMap<String, String>, key: &str, skip_empty: bool) -> String {
    let joined = params
        .iter()
        .filter(|(_, value)| !skip_empty || !value.is_empty())
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    md5_hex(&format!("{}{key}", stripslashes(&joined)))
}

impl PaymentDriver for EPayDriver {
    fn name(&self) -> &'static str {
        "EPay"
    }

    fn pay(&self, request: &PayRequest) -> Result<PayResponse, PaymentError> {
        if request.currency != self.currency {
            return Err(PaymentError::Mismatch);
        }
        let mut params = BTreeMap::from([
            ("money".to_owned(), format_money_minor(request.amount_minor)),
            ("name".to_owned(), request.trade_no.clone()),
            ("notify_url".to_owned(), request.notify_url.clone()),
            ("return_url".to_owned(), request.return_url.clone()),
            ("out_trade_no".to_owned(), request.trade_no.clone()),
            ("pid".to_owned(), self.pid.clone()),
        ]);
        if !self.pay_type.is_empty() {
            params.insert("type".to_owned(), self.pay_type.clone());
        }
        let sign = epay_sign(&params, &self.key, false);
        params.insert("sign".to_owned(), sign);
        params.insert("sign_type".to_owned(), "MD5".to_owned());
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params.iter())
            .finish();
        Ok(PayResponse {
            kind: 1,
            data: json!(format!("{}/submit.php?{query}", self.url)),
        })
    }

    fn verify_notify(&self, notification: &Notification, _: i64) -> Result<Verified, PaymentError> {
        let mut params = notification.params.clone();
        let sign = params.remove("sign").ok_or(PaymentError::BadSignature)?;
        params.remove("sign_type");
        let sign = sign.to_ascii_lowercase();
        // Upstream hashes every field; the EPay protocol drops empty ones. Accept either form.
        let strict = epay_sign(&params, &self.key, false);
        let relaxed = epay_sign(&params, &self.key, true);
        let first = ct_eq(sign.as_bytes(), strict.as_bytes());
        let second = ct_eq(sign.as_bytes(), relaxed.as_bytes());
        if !(first | second) {
            return Err(PaymentError::BadSignature);
        }
        let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
        if get("trade_status") != "TRADE_SUCCESS"
            || !ct_eq(get("pid").as_bytes(), self.pid.as_bytes())
        {
            return Err(PaymentError::Mismatch);
        }
        let (trade_no, callback_no) = (get("out_trade_no"), get("trade_no"));
        if trade_no.is_empty() || callback_no.is_empty() || callback_no.len() > 128 {
            return Err(PaymentError::Malformed);
        }
        Ok(Verified {
            trade_no: trade_no.to_owned(),
            callback_no: callback_no.to_owned(),
            amount_minor: parse_money_minor(get("money")).ok_or(PaymentError::Malformed)?,
            currency: self.currency.clone(),
            event_id: None,
        })
    }
}

// ----- Stripe-style --------------------------------------------------------------------------

pub(crate) struct StripeDriver {
    secret: String,
    checkout_url: String,
    currency: String,
    tolerance_secs: i64,
    guard: &'static ReplayGuard,
}

/// Splits `t=..,v1=..,v1=..`; unknown schemes (`v0`) are ignored like Stripe's libraries do.
fn parse_stripe_header(header: &str) -> Option<(i64, Vec<String>)> {
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", value)) => timestamp = value.parse::<i64>().ok(),
            Some(("v1", value)) => signatures.push(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    (!signatures.is_empty()).then_some((timestamp?, signatures))
}

/// Header value a gateway (or a test) would send for `body` signed at `timestamp`.
#[cfg(test)]
pub(crate) fn stripe_signature_header(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut message = format!("{timestamp}.").into_bytes();
    message.extend_from_slice(body);
    format!(
        "t={timestamp},v1={}",
        hmac_sha256_hex(secret.as_bytes(), &message)
    )
}

impl PaymentDriver for StripeDriver {
    fn name(&self) -> &'static str {
        "Stripe"
    }

    fn pay(&self, request: &PayRequest) -> Result<PayResponse, PaymentError> {
        if !request.currency.eq_ignore_ascii_case(&self.currency) {
            return Err(PaymentError::Mismatch);
        }
        let mut link =
            url::Url::parse(&self.checkout_url).map_err(|_| PaymentError::Misconfigured)?;
        link.query_pairs_mut()
            .append_pair("client_reference_id", &request.trade_no);
        Ok(PayResponse {
            kind: 1,
            data: json!(link.to_string()),
        })
    }

    fn verify_notify(
        &self,
        notification: &Notification,
        now: i64,
    ) -> Result<Verified, PaymentError> {
        let header = notification
            .signature_header
            .as_deref()
            .ok_or(PaymentError::BadSignature)?;
        let (timestamp, candidates) =
            parse_stripe_header(header).ok_or(PaymentError::BadSignature)?;
        let mut message = format!("{timestamp}.").into_bytes();
        message.extend_from_slice(&notification.body);
        let expected = hmac_sha256_hex(self.secret.as_bytes(), &message);
        // Evaluate every candidate so timing does not reveal which one matched.
        let matched = candidates.iter().fold(false, |acc, candidate| {
            acc | ct_eq(candidate.as_bytes(), expected.as_bytes())
        });
        if !matched {
            return Err(PaymentError::BadSignature);
        }
        if (now - timestamp).abs() > self.tolerance_secs {
            return Err(PaymentError::Stale);
        }
        let event: Value =
            serde_json::from_slice(&notification.body).map_err(|_| PaymentError::Malformed)?;
        let event_id = event
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 255)
            .ok_or(PaymentError::Malformed)?;
        if self.guard.is_seen(event_id, now) {
            return Err(PaymentError::Replay);
        }
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            kind,
            "checkout.session.completed" | "payment_intent.succeeded"
        ) {
            return Err(PaymentError::Mismatch);
        }
        let object = event
            .pointer("/data/object")
            .filter(|value| value.is_object())
            .ok_or(PaymentError::Malformed)?;
        if object
            .get("payment_status")
            .and_then(Value::as_str)
            .is_some_and(|status| status != "paid")
        {
            return Err(PaymentError::Mismatch);
        }
        let text = |name: &str| object.get(name).and_then(Value::as_str).unwrap_or_default();
        let trade_no = [text("client_reference_id"), text("trade_no")]
            .into_iter()
            .find(|value| !value.is_empty())
            .or_else(|| object.pointer("/metadata/trade_no").and_then(Value::as_str))
            .ok_or(PaymentError::Malformed)?;
        let amount = object
            .get("amount_total")
            .or_else(|| object.get("amount_received"))
            .or_else(|| object.get("amount"))
            .and_then(Value::as_i64)
            .ok_or(PaymentError::Malformed)?;
        let callback_no = [text("payment_intent"), text("id")]
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or(event_id);
        Ok(Verified {
            trade_no: trade_no.to_owned(),
            callback_no: callback_no.to_owned(),
            amount_minor: amount,
            currency: text("currency").to_ascii_uppercase(),
            event_id: Some(event_id.to_owned()),
        })
    }

    fn commit_event(&self, verified: &Verified, now: i64) {
        if let Some(id) = &verified.event_id {
            self.guard.remember(id, now + self.tolerance_secs + 1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// database glue
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckoutError {
    OrderNotFound,
    OrderExpired,
    PaymentUnavailable,
    Misconfigured,
    Settlement(&'static str),
    Database,
}

impl From<SqlxError> for CheckoutError {
    fn from(_: SqlxError) -> Self {
        Self::Database
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn public_base() -> String {
    env::var("SEVENBOARD_PUBLIC_URL")
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_owned()
}

/// Enabled gateways in upstream shape (`id` is the numeric compat id, never the UUID).
// 管理端对照V2/Admin/PaymentController.php：只支持现有Manual/EPay/Stripe驱动。
// 有意差异：config只允许公开驱动字段与secret_ref，读返回secret_configured不返回引用；
// 不解析/输出秘密，不执行真实支付。已有attempts网关拒绝删除，需停用保留账务。
// getPaymentForm返回字段描述而非插件表单；GET扩展并保留上游POST。
// notify_domain以隔离的_admin_notify_domain管理元键持久化；不进入驱动白名单或返回config。
// fetch的uuid为支付方式原生UUID，notify_url=SEVENBOARD_PUBLIC_URL+
// /api/v1/guest/payment/notify/{driver}/{uuid}（与结账回调一致，未配置时为相对路径）；
// 本轮只保存/回显notify_domain，不改变既有checkout公共回调语义。
// save不强制app_url；notify_domain真实保存但notify_domain_effective=false，绝不默示回调覆盖。
// admin_skin_contract=3的新预览拒绝非空域名变更（已存合法域名原样回带允许）。
// 手续费比例最多三位小数、四舍五入沿现有支付函数；新网关默认停用。
pub(crate) fn admin_percent(v: Option<&Value>) -> Option<i32> {
    let Some(v) = v else { return Some(0) };
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 3
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || (text.contains('.') && fraction.is_empty())
    {
        return None;
    }
    let milli = whole
        .parse::<i32>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(format!("{fraction:0<3}").parse::<i32>().ok()?)?;
    (0..=100_000).contains(&milli).then_some(milli)
}

// Exact decimal text for the skin adapter; old numeric response fields keep their types.
fn admin_percent_text(milli: i32) -> String {
    let text = format!("{}.{:03}", milli / 1000, milli % 1000);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn admin_fixed(v: &Value) -> Option<i64> {
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => return None,
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<i64>()
        .ok()
        .filter(|n| (0..=1_000_000_000_000).contains(n))
}

fn admin_enable(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) if n.as_i64() == Some(0) => Some(false),
        Value::Number(n) if n.as_i64() == Some(1) => Some(true),
        Value::String(s) if s == "0" => Some(false),
        Value::String(s) if s == "1" => Some(true),
        _ => None,
    }
}

fn payment_keep_marker(v: &Value) -> bool {
    v.is_null()
        || v.is_boolean()
        || v.as_str().is_some_and(|s| {
            let s = s.trim();
            s.is_empty()
                || matches!(
                    s,
                    "******"
                        | "********"
                        | "••••••"
                        | "••••••••"
                        | "[REDACTED]"
                        | "[redacted]"
                        | "<redacted>"
                        | "已配置"
                )
        })
}
fn payment_num(map: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}
pub(crate) fn valid_public_payment_config(driver: &str, config: &Value) -> bool {
    let Some(map) = config.as_object() else {
        return false;
    };
    let allowed = match driver {
        "Manual" => &["currency", "instructions"][..],
        "EPay" => &["currency", "url", "pid", "type", "secret_ref"][..],
        "Stripe" => &[
            "currency",
            "checkout_url",
            "tolerance_secs",
            "secret_ref",
            "api_secret_ref",
            "payment_link_id",
        ][..],
        _ => return false,
    };
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return false;
    }
    if map.iter().any(|(k, v)| {
        if k == "tolerance_secs" {
            !v.as_i64().is_some_and(|n| (30..=3600).contains(&n))
        } else {
            !v.is_string()
        }
    }) {
        return false;
    }
    // Explicit admin URL edits cannot carry userinfo or fragment material; do not alter the
    // runtime driver's URL semantics in this admin-only change.
    for key in ["url", "checkout_url"] {
        if let Some(raw) = map.get(key).and_then(Value::as_str)
            && !url::Url::parse(raw).is_ok_and(|u| {
                u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.fragment().is_none()
            })
        {
            return false;
        }
    }
    if driver == "EPay"
        && (!https_or_loopback(&config_text(config, "url"))
            || config_text(config, "pid").is_empty())
    {
        return false;
    }
    if driver == "Stripe" && !https_or_loopback(&config_text(config, "checkout_url")) {
        return false;
    }
    if driver != "Manual" && config.get("secret_ref").is_none() {
        return false;
    }
    if let Some(reference) = map.get("secret_ref").and_then(Value::as_str)
        && !valid_secret_ref(reference)
    {
        return false;
    }
    config_currency(config).is_ok()
        && (driver != "Stripe" || stripe_query::valid_query_config(config))
}
// 响应只读元字段必须剥离，fetch→save可往返但不得写入真实config。
pub(crate) fn normalized_admin_payment_config(config: &Value) -> Option<Value> {
    let mut map = config.as_object()?.clone();
    map.remove("secret_configured");
    map.remove("api_secret_configured");
    map.retain(|_, v| !payment_keep_marker(v));
    if let Some(Value::String(raw)) = map.get("tolerance_secs") {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value = raw.parse::<i64>().ok()?;
        map.insert("tolerance_secs".into(), json!(value));
    }
    Some(Value::Object(map))
}

/// String-only public config for the original skin's record<string,string> schema.
/// No configured booleans or secret references are converted to strings.
fn skin_payment_config(driver: &str, config: &Value) -> Value {
    let mut result = serde_json::Map::new();
    if let Some(fields) = payment_form_fields(driver) {
        for (key, _, _, _) in fields {
            let value = if matches!(*key, "secret_ref" | "api_secret_ref") {
                String::new()
            } else {
                match config.get(*key) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                }
            };
            result.insert((*key).into(), json!(value));
        }
    }
    Value::Object(result)
}
pub(crate) fn redacted_payment_config(config: &Value) -> Value {
    let mut c = config.clone();
    if let Some(map) = c.as_object_mut() {
        map.remove("_admin_notify_domain");
        let configured = map.remove("secret_ref").is_some();
        map.insert("secret_configured".into(), json!(configured));
        let configured = map.remove("api_secret_ref").is_some();
        map.insert("api_secret_configured".into(), json!(configured));
    }
    c
}
async fn payment_admin(state: &AppState, h: &HeaderMap) -> Result<(PgPool, i64), Response> {
    let p = state
        .pool
        .as_ref()
        .ok_or_else(|| passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"))?;
    let admin = xboard_admin_access(h, p, "payments.manage").await?;
    Ok((p.clone(), admin))
}
fn admin_pay_fail() -> Response {
    passport_fail(StatusCode::BAD_REQUEST, "支付配置无效或操作不可用")
}
/// Upstream `PaymentController::show`/`drop` do `Payment::find($request->input('id'))` with no
/// FormRequest and answer `fail([400202, '支付方式不存在'])` when it is null; a missing, `null`,
/// empty, non-numeric or unknown `id` all land there, so HTTP 400 with `data: null`.
fn admin_pay_not_found() -> Response {
    passport_fail(StatusCode::BAD_REQUEST, "支付方式不存在")
}
pub(crate) async fn save_admin_payment(
    pool: &PgPool,
    map: &serde_json::Map<String, Value>,
) -> Result<i64, SqlxError> {
    let mut tx = pool.begin().await?;
    let id = save_admin_payment_tx(&mut tx, map).await?;
    tx.commit().await?;
    Ok(id)
}
pub(crate) async fn save_admin_payment_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
) -> Result<i64, SqlxError> {
    save_admin_payment_tx_contract(tx, map, false).await
}

async fn save_admin_payment_tx_contract(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
    skin_contract: bool,
) -> Result<i64, SqlxError> {
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.chars().count() <= 100)
        .ok_or_else(|| SqlxError::Protocol("invalid".into()))?;
    let driver = map
        .get("payment")
        .and_then(Value::as_str)
        .ok_or_else(|| SqlxError::Protocol("invalid".into()))?;
    let invalid = || SqlxError::Protocol("invalid".into());
    if admin_payment_save_validation(map).is_some() {
        return Err(invalid());
    }
    let id = payment_num(map, "id");
    if map.get("id").is_some_and(|v| !v.is_null()) && id.is_none() {
        return Err(invalid());
    }
    let old = if let Some(id) = id {
        Some(db_query("SELECT driver,config,icon,handling_fee_fixed,handling_fee_percent_milli FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE")
            .bind(id).fetch_optional(&mut **tx).await?
            .ok_or_else(|| SqlxError::Protocol("not_found".into()))?)
    } else {
        None
    };
    let mut config = old
        .as_ref()
        .filter(|r| r.get::<String, _>("driver") == driver)
        .map(|r| r.get::<Value, _>("config"))
        .unwrap_or(json!({}));
    let old_domain = old.as_ref().and_then(|r| {
        r.get::<Value, _>("config")
            .get("_admin_notify_domain")
            .cloned()
    });
    config
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove("_admin_notify_domain");
    // URL/type validation above applies even when resubmitting a stored value. Strict preview
    // may carry back identical metadata, but cannot claim a changed domain is an active callback.
    if skin_contract && let Some(Value::String(domain)) = map.get("notify_domain") {
        let domain = domain.trim();
        if !domain.is_empty() && old_domain.as_ref().and_then(Value::as_str) != Some(domain) {
            return Err(SqlxError::Protocol("notify_domain_unsupported".into()));
        }
    }
    let empty_config = json!({});
    let raw_config = map.get("config").unwrap_or(&empty_config);
    if raw_config.get("_admin_notify_domain").is_some() {
        return Err(invalid());
    }
    let fields = payment_form_fields(driver).ok_or_else(invalid)?;
    if raw_config
        .as_object()
        .ok_or_else(invalid)?
        .keys()
        .any(|key| {
            !matches!(key.as_str(), "secret_configured" | "api_secret_configured")
                && !fields.iter().any(|(name, _, _, _)| *name == key.as_str())
        })
    {
        return Err(invalid());
    }
    let patch = normalized_admin_payment_config(raw_config).ok_or_else(invalid)?;
    config
        .as_object_mut()
        .ok_or_else(invalid)?
        .extend(patch.as_object().ok_or_else(invalid)?.clone());
    // Blank/sanitized form values always mean keep. Clearing optional config is explicit.
    if let Some(clear) = map.get("config_clear") {
        for key in clear.as_array().ok_or_else(invalid)? {
            let key = key.as_str().ok_or_else(invalid)?;
            if ![
                "currency",
                "instructions",
                "type",
                "tolerance_secs",
                "api_secret_ref",
                "payment_link_id",
            ]
            .contains(&key)
                || patch.get(key).is_some()
            {
                return Err(invalid());
            }
            config.as_object_mut().ok_or_else(invalid)?.remove(key);
        }
    }
    if !valid_public_payment_config(driver, &config) {
        return Err(invalid());
    }
    // Admin-only metadata: persist honestly without widening the driver config whitelist.
    // Checkout/public notify_url retain their existing global-base semantics in this work package.
    let domain = match map.get("notify_domain") {
        None => old_domain,
        Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(json!(s.trim())),
        _ => return Err(invalid()),
    };
    if let Some(domain) = domain {
        config["_admin_notify_domain"] = domain;
    }
    let fixed = match map.get("handling_fee_fixed") {
        Some(v) => admin_fixed(v).ok_or_else(invalid)?,
        None => old
            .as_ref()
            .map(|r| r.get("handling_fee_fixed"))
            .unwrap_or(0),
    };
    let percent = match map.get("handling_fee_percent") {
        Some(v) => admin_percent(Some(v)).ok_or_else(invalid)?,
        None => old
            .as_ref()
            .map(|r| r.get("handling_fee_percent_milli"))
            .unwrap_or(0),
    };
    let icon = match map.get("icon") {
        None => old
            .as_ref()
            .and_then(|r| r.get::<Option<String>, _>("icon")),
        Some(Value::Null) => None,
        Some(Value::String(s)) if s.chars().count() <= 512 => Some(s.clone()),
        _ => return Err(invalid()),
    };
    let enabled = map
        .get("enable")
        .map(|v| admin_enable(v).ok_or_else(invalid))
        .transpose()?;
    let sort = if map.contains_key("sort") {
        Some(i32::try_from(payment_num(map, "sort").ok_or_else(invalid)?).map_err(|_| invalid())?)
    } else {
        None
    };
    let saved = if let Some(id) = id {
        db_query("UPDATE payments SET name=$2,driver=$3,config=$4,icon=$5,handling_fee_fixed=$6,handling_fee_percent_milli=$7,enable=COALESCE($8,enable),sort=COALESCE($9,sort) WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null() RETURNING compat_payment_id").bind(id).bind(name).bind(driver).bind(config).bind(icon).bind(fixed).bind(percent).bind(enabled).bind(sort).fetch_one(&mut **tx).await?
    } else {
        db_query("INSERT INTO payments(tenant_id,name,driver,config,icon,handling_fee_fixed,handling_fee_percent_milli,enable,sort) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,$6,$7,$8 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_payment_id").bind(name).bind(driver).bind(config).bind(icon).bind(fixed).bind(percent).bind(enabled.unwrap_or(false)).bind(sort.unwrap_or(0)).fetch_one(&mut **tx).await?
    };
    saved.try_get("compat_payment_id")
}
pub(crate) async fn action_admin_payment(
    pool: &PgPool,
    id: i64,
    delete: bool,
) -> Result<(), SqlxError> {
    let mut tx = pool.begin().await?;
    action_admin_payment_tx(&mut tx, id, delete).await?;
    tx.commit().await
}
pub(crate) async fn action_admin_payment_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    id: i64,
    delete: bool,
) -> Result<(), SqlxError> {
    let r=db_query("SELECT id FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(id).fetch_optional(&mut **tx).await?.ok_or_else(||SqlxError::Protocol("not_found".into()))?;
    let native = r.try_get::<Uuid, _>("id")?;
    if delete {
        if db_query("SELECT id FROM payment_attempts WHERE payment_id=$1 AND tenant_id=sevenboard_tenant_or_null() LIMIT 1").bind(native).fetch_optional(&mut **tx).await?.is_some(){return Err(SqlxError::Protocol("payment_in_use".into()));}
        db_query("DELETE FROM payments WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(native)
            .execute(&mut **tx)
            .await?;
    } else {
        db_query("UPDATE payments SET enable=NOT enable WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(native).execute(&mut **tx).await?;
    }
    Ok(())
}
pub(crate) async fn sort_admin_payments(pool: &PgPool, ids: &[i64]) -> Result<(), SqlxError> {
    let mut tx = pool.begin().await?;
    sort_admin_payments_tx(&mut tx, ids).await?;
    tx.commit().await
}
pub(crate) async fn sort_admin_payments_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    ids: &[i64],
) -> Result<(), SqlxError> {
    if ids.len() > 1000 || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len() {
        return Err(SqlxError::Protocol("invalid".into()));
    }
    for (index, id) in ids.iter().enumerate() {
        let affected=db_query("UPDATE payments SET sort=$2 WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).bind((index+1)as i32).execute(&mut **tx).await?.rows_affected();
        if affected != 1 {
            return Err(SqlxError::Protocol("not_found".into()));
        }
    }
    Ok(())
}
pub(crate) async fn xboard_admin_payment_fetch(
    State(s): State<AppState>,
    h: HeaderMap,
) -> Response {
    let (p, _) = match payment_admin(&s, &h).await {
        Ok(p) => p,
        Err(e) => return e,
    };
    match db_query("SELECT *,EXTRACT(EPOCH FROM created_at)::bigint AS created,EXTRACT(EPOCH FROM updated_at)::bigint AS updated FROM payments WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY sort,compat_payment_id").fetch_all(&p).await {Ok(rows)=>{let base=public_base();let result=rows.iter().map(|r|json!({"uuid":r.get::<Uuid,_>("id").to_string(),"notify_url":format!("{base}/api/v1/guest/payment/notify/{}/{}",r.get::<String,_>("driver"),r.get::<Uuid,_>("id")),"notify_domain":r.get::<Value,_>("config").get("_admin_notify_domain").cloned().unwrap_or(Value::Null),"notify_domain_effective":false,"id":r.get::<i64,_>("compat_payment_id"),"name":r.get::<String,_>("name"),"payment":r.get::<String,_>("driver"),"config":redacted_payment_config(&r.get::<Value,_>("config")),"skin_config":skin_payment_config(&r.get::<String,_>("driver"), &r.get::<Value,_>("config")),"skin_handling_fee_percent":admin_percent_text(r.get::<i32,_>("handling_fee_percent_milli")),"icon":r.get::<Option<String>,_>("icon"),"enable":r.get::<bool,_>("enable"),"sort":r.get::<i32,_>("sort"),"handling_fee_fixed":r.get::<i64,_>("handling_fee_fixed"),"handling_fee_percent":f64::from(r.get::<i32,_>("handling_fee_percent_milli"))/1000.0,"created_at":r.get::<i64,_>("created"),"updated_at":r.get::<i64,_>("updated")})).collect::<Vec<_>>();passport_ok(json!(result))},Err(_)=>admin_pay_fail()}
}
/// Upstream `PaymentController::save` runs `$request->validate(..)` with custom Chinese messages,
/// after the global `TrimStrings` + `ConvertEmptyStringsToNull` middleware, and answers HTTP 422
/// with the first failing rule's message (rule order: name, payment, config, notify_domain,
/// handling_fee_fixed, handling_fee_percent). Only the rules that carry a custom message are
/// mirrored here; every other invalid input keeps the generic 400 from `save_admin_payment_tx`.
/// Divergences: `config: {}` is accepted (Laravel `required` rejects an empty array) and
/// `notify_domain` persists as isolated admin metadata; it does not override checkout callbacks.
fn admin_payment_save_validation(map: &serde_json::Map<String, Value>) -> Option<&'static str> {
    let blank = |key: &str| match map.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    };
    if blank("name") {
        return Some("显示名称不能为空");
    }
    if blank("payment") {
        return Some("网关参数不能为空");
    }
    if blank("config") && payment_num(map, "id").is_none() {
        return Some("配置参数不能为空");
    }
    if let Some(Value::String(domain)) = map.get("notify_domain") {
        let domain = domain.trim();
        let valid = url::Url::parse(domain).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        });
        if !domain.is_empty() && !valid {
            return Some("自定义通知域名格式有误");
        }
    } else if map.get("notify_domain").is_some_and(|v| !v.is_null()) {
        return Some("自定义通知域名格式有误");
    }
    if map
        .get("handling_fee_fixed")
        .is_some_and(|v| admin_fixed(v).is_none())
    {
        return Some("固定手续费格式有误");
    }
    if map
        .get("handling_fee_percent")
        .is_some_and(|v| admin_percent(Some(v)).is_none())
    {
        return Some("百分比手续费范围须在0-100之间");
    }
    if map.get("enable").is_some_and(|v| admin_enable(v).is_none()) {
        return Some("启用状态格式有误");
    }
    None
}
/// Preserve original JSON numeric fee tokens before any arithmetic. serde_json::Value alone
/// rounds long decimals through its default Number representation, so lexical precision matters.
/// Existing form-urlencoded string inputs already retain their exact text.
pub(crate) fn admin_payment_save_body(
    h: &HeaderMap,
    b: &Bytes,
) -> Option<serde_json::Map<String, Value>> {
    let mut map = parse_body(h, b)?;
    if !h
        .get(CONTENT_TYPE)?
        .to_str()
        .ok()?
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return Some(map);
    }
    let mut i = 0;
    let skip = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip(&mut i);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut seen = std::collections::HashSet::new();
    loop {
        skip(&mut i);
        if b.get(i) == Some(&b'}') {
            break;
        }
        let key_start = i;
        if b.get(i) != Some(&b'"') {
            return None;
        }
        i += 1;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 2,
                b'"' => {
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        let key: String = serde_json::from_slice(b.get(key_start..i)?).ok()?;
        if !seen.insert(key.clone()) {
            return None;
        }
        skip(&mut i);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        skip(&mut i);
        let start = i;
        let mut depth = 0usize;
        let mut quoted = false;
        while i < b.len() {
            let c = b[i];
            if quoted {
                if c == b'\\' {
                    i += 2;
                    continue;
                }
                if c == b'"' {
                    quoted = false;
                }
            } else {
                match c {
                    b'"' => quoted = true,
                    b'[' | b'{' => depth += 1,
                    b']' | b'}' if depth > 0 => depth -= 1,
                    b',' | b'}' if depth == 0 => break,
                    _ => {}
                }
            }
            i += 1;
        }
        if matches!(key.as_str(), "handling_fee_fixed" | "handling_fee_percent")
            && b.get(start)
                .is_some_and(|c| c.is_ascii_digit() || *c == b'-')
        {
            let raw = std::str::from_utf8(b.get(start..i)?).ok()?.trim_end();
            // Fixed fee JSON numbers must be integer tokens; string validation is identical.
            map.insert(key, json!(raw));
        }
        skip(&mut i);
        match b.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => break,
            _ => return None,
        }
    }
    Some(map)
}
#[cfg(test)]
pub(crate) async fn xboard_admin_payment_save(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    admin_payment_save_response(s, h, b, false).await
}

/// Route-only adapter. Keeps the legacy directly-called handler signature stable.
pub(crate) async fn xboard_admin_payment_save_skin_contract(
    State(s): State<AppState>,
    h: HeaderMap,
    RawQuery(query): RawQuery,
    b: Bytes,
) -> Response {
    let skin_contract = query.as_deref().is_some_and(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .any(|(k, v)| k == "admin_skin_contract" && v == "3")
    });
    admin_payment_save_response(s, h, b, skin_contract).await
}

async fn admin_payment_save_response(
    s: AppState,
    h: HeaderMap,
    b: Bytes,
    skin_contract: bool,
) -> Response {
    let (p, admin) = match payment_admin(&s, &h).await {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(map) = admin_payment_save_body(&h, &b) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "支付配置请求格式有误");
    };
    if let Some(message) = admin_payment_save_validation(&map) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message);
    }
    let result = async {
        let mut tx = p.begin().await?;
        let id = if skin_contract {
            save_admin_payment_tx_contract(&mut tx, &map, true).await?
        } else {
            save_admin_payment_tx(&mut tx, &map).await?
        };
        let details = json!({"payment": map.get("payment"), "created": map.get("id").is_none_or(Value::is_null)});
        payment_audit(&mut tx, admin, "payment.save", id, details).await?;
        tx.commit().await
    }
    .await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(SqlxError::Protocol(code)) if code == "notify_domain_unsupported" => passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "当前预览不支持自定义通知域名生效，请使用实际通知地址 notify_url",
        ),
        Err(_) => admin_pay_fail(),
    }
}
/// Audit row inside the payment write transaction; secrets/config are never copied into details.
async fn payment_audit(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    admin: i64,
    action: &str,
    id: i64,
    details: Value,
) -> Result<(), SqlxError> {
    db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, $2, 'payment', $3, 'success', $4 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin)
    .bind(action)
    .bind(id.to_string())
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}
pub(crate) async fn xboard_admin_payment_show(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    payment_action_handler(s, h, b, false).await
}
pub(crate) async fn xboard_admin_payment_drop(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    payment_action_handler(s, h, b, true).await
}
async fn payment_action_handler(s: AppState, h: HeaderMap, b: Bytes, delete: bool) -> Response {
    let (p, admin) = match payment_admin(&s, &h).await {
        Ok(p) => p,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let Some(id) = payment_num(&map, "id") else {
        return admin_pay_not_found();
    };
    let action = if delete {
        "payment.drop"
    } else {
        "payment.show"
    };
    let result = async {
        let mut tx = p.begin().await?;
        action_admin_payment_tx(&mut tx, id, delete).await?;
        payment_audit(&mut tx, admin, action, id, json!({})).await?;
        tx.commit().await
    }
    .await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(SqlxError::Protocol(m)) if m == "payment_in_use" => passport_fail(
            StatusCode::BAD_REQUEST,
            "该支付方式已有支付记录，不能删除，请改为停用",
        ),
        Err(SqlxError::Protocol(m)) if m == "not_found" => admin_pay_not_found(),
        Err(_) => admin_pay_fail(),
    }
}
pub(crate) async fn xboard_admin_payment_sort(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let (p, admin) = match payment_admin(&s, &h).await {
        Ok(p) => p,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let ids = map
        .get("ids")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().map(|v| v.as_i64()).collect::<Option<Vec<_>>>());
    let Some(ids) = ids else {
        return admin_pay_fail();
    };
    // Upstream validates `ids` as `required|array`, so an empty batch is refused instead of
    // succeeding as a no-op（上游 422「参数有误」，本模块统一用 400 失败信封）。
    if ids.is_empty() {
        return admin_pay_fail();
    }
    let result = async {
        let mut tx = p.begin().await?;
        sort_admin_payments_tx(&mut tx, &ids).await?;
        payment_audit(&mut tx, admin, "payment.sort", 0, json!({"ids": ids})).await?;
        tx.commit().await
    }
    .await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => admin_pay_fail(),
    }
}
#[derive(Deserialize)]
pub(crate) struct PaymentFormQuery {
    payment: Option<String>,
    id: Option<String>,
}
/// Native payment drivers. Upstream lists plugin-provided methods; 7Board ships these drivers
/// natively (see the module header) and refuses anything else.
pub(crate) const ADMIN_PAYMENT_DRIVERS: [&str; 3] = ["Manual", "EPay", "Stripe"];
pub(crate) async fn xboard_admin_payment_methods(
    State(s): State<AppState>,
    h: HeaderMap,
) -> Response {
    if let Err(e) = payment_admin(&s, &h).await {
        return e;
    }
    passport_ok(json!(ADMIN_PAYMENT_DRIVERS))
}
pub(crate) async fn xboard_admin_payment_form_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let map = parse_body(&h, &b).unwrap_or_default();
    let text = |k: &str| {
        map.get(k).and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
    };
    xboard_admin_payment_form(
        State(s),
        h,
        Query(PaymentFormQuery {
            payment: text("payment"),
            id: text("id"),
        }),
    )
    .await
}
/// `(key, type, label, description)` per driver, mirroring upstream `PaymentService::form()`.
/// `secret_ref` replaces upstream's plaintext key: it is a reference, and its value is never echoed.
pub(crate) fn payment_form_fields(
    driver: &str,
) -> Option<&'static [(&'static str, &'static str, &'static str, &'static str)]> {
    const CURRENCY: (&str, &str, &str, &str) = (
        "currency",
        "string",
        "结算币种",
        "三位大写币种代码，留空为 CNY",
    );
    const SECRET: (&str, &str, &str, &str) = (
        "secret_ref",
        "password",
        "密钥引用",
        "env:SEVENBOARD_PAY_* 或 file:/绝对路径；留空保持原值，不保存明文密钥",
    );
    match driver {
        "Manual" => Some(&[
            CURRENCY,
            (
                "instructions",
                "text",
                "付款说明",
                "展示给用户的线下付款说明",
            ),
        ]),
        "EPay" => Some(&[
            (
                "url",
                "string",
                "支付网关地址",
                "完整网关地址，必须为 https",
            ),
            ("pid", "string", "商户ID", "请填写商户ID"),
            SECRET,
            (
                "type",
                "string",
                "支付类型",
                "如 alipay、wxpay、qqpay，可自定义",
            ),
            CURRENCY,
        ]),
        "Stripe" => Some(&[
            (
                "checkout_url",
                "string",
                "Checkout / Payment Link 地址",
                "必须为 https",
            ),
            SECRET,
            (
                "api_secret_ref",
                "password",
                "Stripe 查单密钥引用",
                "env:SEVENBOARD_PAY_* 或 file:/绝对路径；留空保持原值，不回显引用",
            ),
            (
                "payment_link_id",
                "string",
                "Stripe Payment Link ID",
                "对应上述链接的 plink_*；主动查单必需",
            ),
            (
                "tolerance_secs",
                "number",
                "签名时间容差(秒)",
                "30-3600，默认 300",
            ),
            CURRENCY,
        ]),
        _ => None,
    }
}
pub(crate) async fn xboard_admin_payment_form(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<PaymentFormQuery>,
) -> Response {
    let (p, _) = match payment_admin(&s, &h).await {
        Ok(p) => p,
        Err(e) => return e,
    };
    let fail = || passport_fail(StatusCode::BAD_REQUEST, "支付方式不存在或未启用");
    let Some(driver) = q.payment.as_deref() else {
        return fail();
    };
    let Some(fields) = payment_form_fields(driver) else {
        return fail();
    };
    let mut config = Value::Null;
    if let Some(raw) = q.id.as_deref().filter(|s| !s.is_empty()) {
        let Ok(id) = raw.parse::<i64>() else {
            return fail();
        };
        match db_query("SELECT driver,config FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_optional(&p).await {
            Ok(Some(row)) => {
                if row.get::<String, _>("driver") == driver {
                    config = row.get::<Value, _>("config");
                }
            }
            Ok(None) => return fail(),
            Err(_) => return admin_pay_fail(),
        }
    }
    let mut form = serde_json::Map::new();
    for (key, kind, label, description) in fields {
        let value = if matches!(*key, "secret_ref" | "api_secret_ref") {
            json!("")
        } else {
            config.get(*key).cloned().unwrap_or(json!(""))
        };
        form.insert((*key).to_owned(), json!({"type": kind, "label": label, "placeholder": "", "description": description, "value": value, "skin_value": skin_payment_config(driver, &config).get(*key).cloned().unwrap_or(json!("")), "options": [], "configured": matches!(*key,"secret_ref"|"api_secret_ref") && config.get(*key).is_some()}));
    }
    passport_ok(Value::Object(form))
}

pub(crate) async fn list_payment_methods(pool: &PgPool) -> Result<Value, SqlxError> {
    let rows = db_query(
        "SELECT compat_payment_id, name, driver, icon, handling_fee_fixed, handling_fee_percent_milli \
         FROM payments WHERE enable AND tenant_id = sevenboard_tenant_or_null() \
         AND (driver <> 'EPay' OR COALESCE((SELECT installed AND enabled FROM plugin_states \
              WHERE tenant_id=sevenboard_tenant_or_null() AND code='epay'), true)) \
         ORDER BY sort ASC, compat_payment_id ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| {
                let milli = row
                    .try_get::<i32, _>("handling_fee_percent_milli")
                    .unwrap_or_default();
                json!({
                    "id": row.try_get::<i64, _>("compat_payment_id").unwrap_or_default(),
                    "name": row.try_get::<String, _>("name").unwrap_or_default(),
                    "payment": row.try_get::<String, _>("driver").unwrap_or_default(),
                    "icon": row.try_get::<Option<String>, _>("icon").ok().flatten(),
                    "handling_fee_fixed": row.try_get::<i64, _>("handling_fee_fixed").unwrap_or_default(),
                    "handling_fee_percent": f64::from(milli) / 1000.0,
                })
            })
            .collect(),
    ))
}

/// Creates (or reuses) a pending attempt and asks the driver for the payment instruction.
/// Returns the upstream `(type, data)` pair.
pub(crate) async fn create_checkout(
    pool: &PgPool,
    user_id: Uuid,
    trade_no: &str,
    compat_payment_id: Option<i64>,
    resolver: SecretResolver<'_>,
) -> Result<(i64, Value), CheckoutError> {
    let order = db_query(
        "SELECT id, amount_minor, (expires_at <= now()) AS expired FROM orders \
         WHERE trade_no = $1 AND user_id = $2 AND status = 'pending' \
         AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(trade_no)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(CheckoutError::OrderNotFound)?;
    let order_id: Uuid = order.try_get("id")?;
    let amount: i64 = order.try_get("amount_minor")?;
    if order.try_get::<bool, _>("expired").unwrap_or(true) {
        return Err(CheckoutError::OrderExpired);
    }
    if amount <= 0 {
        act_order(
            pool,
            trade_no,
            Some(user_id),
            "paid",
            None,
            None,
            None,
            None,
        )
        .await
        .map_err(|error| CheckoutError::Settlement(error.code()))?;
        return Ok((-1, json!(true)));
    }
    let payment = db_query(
        "SELECT id, driver, config, handling_fee_fixed, handling_fee_percent_milli FROM payments \
         WHERE compat_payment_id = $1 AND enable AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(compat_payment_id.ok_or(CheckoutError::PaymentUnavailable)?)
    .fetch_optional(pool)
    .await?
    .ok_or(CheckoutError::PaymentUnavailable)?;
    let payment_id: Uuid = payment.try_get("id")?;
    let driver_name: String = payment.try_get("driver")?;
    // Shared lock linearizes checkout against plugin mutations, including absent-row defaults.
    // Keep it through attempt creation; already-created notifications deliberately remain valid.
    let mut checkout_tx = pool.begin().await?;
    if driver_name == "EPay" {
        db_query("SELECT pg_advisory_xact_lock_shared(hashtextextended(sevenboard_tenant_or_null()::text || ':epay', 0))")
            .execute(&mut *checkout_tx).await?;
        if !plugin_enabled(&mut *checkout_tx, "epay").await? {
            return Err(CheckoutError::PaymentUnavailable);
        }
    }
    let config: Value = payment.try_get("config")?;
    let driver = build_driver(&driver_name, &config, resolver).map_err(|error| match error {
        PaymentError::Unavailable => CheckoutError::PaymentUnavailable,
        _ => CheckoutError::Misconfigured,
    })?;
    let fee = handling_fee_minor(
        amount,
        payment.try_get("handling_fee_fixed")?,
        payment.try_get("handling_fee_percent_milli")?,
    );
    let total = amount
        .checked_add(fee)
        .ok_or(CheckoutError::Misconfigured)?;
    let currency = match config_currency(&config) {
        Ok(value) => value,
        Err(_) => return Err(CheckoutError::Misconfigured),
    };

    let reusable = db_query(
        "SELECT id,request_payload FROM payment_attempts WHERE order_id = $1 AND payment_id = $2 \
         AND status = 'pending' AND amount_minor = $3 AND currency = $4 \
         AND tenant_id = sevenboard_tenant_or_null() ORDER BY created_at DESC LIMIT 1",
    )
    .bind(order_id)
    .bind(payment_id)
    .bind(total)
    .bind(&currency)
    .fetch_optional(&mut *checkout_tx)
    .await?;
    let attempt_id = match &reusable {
        Some(row) => row.try_get::<Uuid, _>("id")?,
        None => Uuid::new_v4(),
    };
    if reusable.is_none() {
        db_query(
            "INSERT INTO payment_attempts (id, order_id, payment_id, provider, provider_trade_no, \
             amount_minor, currency, status, request_payload) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8)",
        )
        .bind(attempt_id)
        .bind(order_id)
        .bind(payment_id)
        .bind(driver.name())
        .bind(attempt_id.to_string())
        .bind(total)
        .bind(&currency)
        .bind(json!({"order_amount_minor": amount, "handling_minor": fee,
            "client_reference_id": if driver.name()=="Stripe" {format!("{trade_no}__{attempt_id}")} else {trade_no.to_owned()},
            "checkout_url": if driver.name()=="Stripe" {url::Url::parse(&config_text(&config,"checkout_url")).ok().map(|mut u| {u.set_query(None);u.set_fragment(None);u.set_username("").ok();u.set_password(None).ok();u.to_string()})} else {None}}))
        .execute(&mut *checkout_tx)
        .await?;
    }
    let base = public_base();
    let response = driver
        .pay(&PayRequest {
            trade_no: if driver.name() == "Stripe" {
                reusable
                    .as_ref()
                    .and_then(|row| row.try_get::<Value, _>("request_payload").ok())
                    .and_then(|payload| {
                        payload
                            .get("client_reference_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| {
                        if reusable.is_some() {
                            trade_no.to_owned()
                        } else {
                            format!("{trade_no}__{attempt_id}")
                        }
                    })
            } else {
                trade_no.to_owned()
            },
            amount_minor: total,
            currency,
            notify_url: format!(
                "{base}/api/v1/guest/payment/notify/{}/{payment_id}",
                driver.name()
            ),
            return_url: format!("{base}/#/order/{trade_no}"),
        })
        .map_err(|_| CheckoutError::Misconfigured)?;
    checkout_tx.commit().await?;
    Ok((response.kind, response.data))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotifyOutcome {
    /// Payment verified and the order is (now or already) settled.
    Settled,
    /// A replay of an event that was already fully processed; acknowledged without side effects.
    Duplicate,
}

/// Verify -> match attempt (order, gateway, amount, currency) -> idempotent settle -> mark attempt.
pub(crate) async fn process_notification(
    pool: &PgPool,
    payment_id: Uuid,
    method: &str,
    notification: &Notification,
    now: i64,
    resolver: SecretResolver<'_>,
) -> Result<NotifyOutcome, PaymentError> {
    let payment = db_query(
        "SELECT driver, config FROM payments \
         WHERE id = $1 AND enable AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(payment_id)
    .fetch_optional(pool)
    .await?
    .ok_or(PaymentError::Unavailable)?;
    let driver_name: String = payment.try_get("driver")?;
    if !driver_name.eq_ignore_ascii_case(method) {
        return Err(PaymentError::Unavailable);
    }
    let config: Value = payment.try_get("config")?;
    let driver = build_driver(&driver_name, &config, resolver)?;
    let verified = match driver.verify_notify(notification, now) {
        Ok(verified) => verified,
        Err(PaymentError::Replay) => return Ok(NotifyOutcome::Duplicate),
        Err(error) => return Err(error),
    };

    let _ = settlement::apply_verified(
        pool,
        payment_id,
        &verified,
        None,
        settlement::SettlementSource::Webhook,
        None,
    )
    .await?;
    driver.commit_event(&verified, now);
    Ok(NotifyOutcome::Settled)
}

fn plain(status: StatusCode, body: &'static str) -> Response {
    (status, [(CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

/// `/api/v1/guest/payment/notify/{method}/{uuid}` (GET and POST, like upstream).
pub(crate) async fn payment_notify(
    State(state): State<AppState>,
    Path((method, uuid)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let fail = |status| plain(status, "fail");
    let Some(pool) = &state.pool else {
        return fail(StatusCode::SERVICE_UNAVAILABLE);
    };
    let Ok(payment_id) = Uuid::parse_str(&uuid) else {
        return fail(StatusCode::UNPROCESSABLE_ENTITY);
    };
    if body.len() > MAX_BODY || method.len() > 32 {
        return fail(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let mut params = BTreeMap::new();
    let is_form = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
        });
    if is_form {
        params.extend(url::form_urlencoded::parse(&body).into_owned());
    }
    // Query parameters are applied last; both sources are covered by the signature either way.
    if let Some(query) = query {
        params.extend(url::form_urlencoded::parse(query.as_bytes()).into_owned());
    }
    let notification = Notification {
        params,
        body: body.to_vec(),
        signature_header: headers
            .get("stripe-signature")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    };
    match process_notification(
        pool,
        payment_id,
        &method,
        &notification,
        unix_now(),
        &resolve_secret_ref,
    )
    .await
    {
        Ok(_) => plain(StatusCode::OK, "success"),
        Err(PaymentError::Database) => fail(StatusCode::SERVICE_UNAVAILABLE),
        Err(PaymentError::Misconfigured) => fail(StatusCode::INTERNAL_SERVER_ERROR),
        Err(_) => fail(StatusCode::UNPROCESSABLE_ENTITY),
    }
}
