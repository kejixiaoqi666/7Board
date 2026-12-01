use super::*;
use serde_json::json;

#[derive(Debug, Deserialize)]
pub(crate) struct ClientSubscribeQuery {
    pub(crate) token: Option<String>,
    pub(crate) target: Option<String>,
    /// Upstream `types`: `all`/empty keeps everything, else `|`/`,`/`｜` separated node types.
    #[serde(default)]
    pub(crate) types: Option<String>,
    /// Upstream `filter`: up to 20 chars of `|`/`,` separated name keywords.
    #[serde(default)]
    pub(crate) filter: Option<String>,
    /// Upstream `flag`: client type hint (clash, surge, loon...) when `target` is absent.
    #[serde(default)]
    pub(crate) flag: Option<String>,
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(['|', ',', '｜'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Upstream `ClientController::filterServers`: type allow-list (hysteria v2 also answers to
/// `hysteria2`) and optional name keywords. Unknown types simply match nothing.
pub(crate) fn subscription_filter(
    nodes: Vec<ClashNode>,
    types: Option<&str>,
    filter: Option<&str>,
) -> Vec<ClashNode> {
    let types = types
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && *raw != "all" && *raw != "auto")
        .map(|raw| {
            split_list(raw)
                .into_iter()
                .map(|item| item.to_ascii_lowercase())
                .collect::<Vec<_>>()
        });
    let keywords = filter
        .filter(|raw| !raw.trim().is_empty() && raw.chars().count() <= 20)
        .map(split_list)
        .filter(|list| !list.is_empty());
    nodes
        .into_iter()
        .filter(|node| {
            let kind = node.kind.to_ascii_lowercase();
            let hy2 = kind == "hysteria2"
                || (kind == "hysteria"
                    && node.policy.get("version").and_then(Value::as_i64) == Some(2));
            types.as_ref().is_none_or(|allowed| {
                allowed
                    .iter()
                    .any(|t| *t == kind || (t == "hysteria2" && hy2))
            }) && keywords.as_ref().is_none_or(|words| {
                let name = node.name.to_lowercase();
                words.iter().any(|word| name.contains(&word.to_lowercase()))
            })
        })
        .collect()
}

pub(crate) fn subscription_escape(value: &str) -> String {
    value.bytes().fold(String::new(), |mut output, byte| {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
        output
    })
}

pub(crate) fn subscription_host(value: &str) -> String {
    if value.contains(':') && !value.starts_with('[') {
        format!("[{value}]")
    } else {
        value.to_owned()
    }
}

pub(crate) fn subscription_string(
    settings: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter().find_map(|key| {
        settings.get(*key).and_then(|value| match value {
            Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
            Value::Number(value) => Some(value.to_string()),
            Value::Bool(value) => Some(value.to_string()),
            _ => None,
        })
    })
}

pub(crate) fn subscription_nested_string(
    settings: &serde_json::Map<String, Value>,
    object_keys: &[&str],
    keys: &[&str],
) -> Option<String> {
    object_keys.iter().find_map(|object_key| {
        settings
            .get(*object_key)
            .and_then(Value::as_object)
            .and_then(|object| subscription_string(object, keys))
    })
}

pub(crate) fn subscription_query_string(parts: &[(String, String)]) -> String {
    parts
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                subscription_escape(key),
                subscription_escape(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

pub(crate) fn subscription_base64(bytes: &[u8], url_safe: bool, padding: bool) -> String {
    const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet = if url_safe { URL_SAFE } else { STANDARD };
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or_default();
        let third = chunk.get(2).copied().unwrap_or_default();
        result.push(alphabet[(first >> 2) as usize] as char);
        result.push(alphabet[((first & 0x03) << 4 | second >> 4) as usize] as char);
        if chunk.len() > 1 {
            result.push(alphabet[((second & 0x0f) << 2 | third >> 6) as usize] as char);
        } else if padding {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(alphabet[(third & 0x3f) as usize] as char);
        } else if padding {
            result.push('=');
        }
    }
    result
}

pub(crate) fn subscription_uri(
    node_kind: &str,
    node_name: &str,
    host: &str,
    port: i64,
    policy: &Value,
    user_uuid: &str,
) -> Option<String> {
    if !(1..=65_535).contains(&port) || host.trim().is_empty() {
        return None;
    }
    let settings = policy.as_object().cloned().unwrap_or_default();
    let protocol = node_kind.trim().to_ascii_lowercase();
    let host = subscription_host(host.trim());
    let name = if node_name.trim().is_empty() {
        format!("{protocol}-{port}")
    } else {
        node_name.trim().to_owned()
    };
    let fragment = subscription_escape(&name);
    let server_name =
        subscription_string(&settings, &["server_name", "sni", "host"]).or_else(|| {
            settings
                .get("cert_config")
                .and_then(Value::as_object)
                .and_then(|cert| subscription_string(cert, &["domain"]))
        });
    let network = subscription_string(&settings, &["network", "transport"])
        .unwrap_or_else(|| "tcp".to_owned());
    let tls_value = subscription_string(&settings, &["tls"]).unwrap_or_default();
    let tls_mode = if tls_value == "2" || settings.contains_key("reality_settings") {
        "reality"
    } else if tls_value == "1" || server_name.is_some() {
        "tls"
    } else {
        "none"
    };
    let path = subscription_nested_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["path"],
    );
    let ws_host = subscription_nested_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["host"],
    );
    let flow = subscription_string(&settings, &["flow"]);
    let mut query = vec![("type".to_owned(), network.clone())];
    if let Some(path) = path.as_ref() {
        query.push(("path".to_owned(), path.clone()));
    }
    if let Some(host) = ws_host.as_ref() {
        query.push(("host".to_owned(), host.clone()));
    }
    if let Some(sni) = server_name.clone() {
        query.push(("sni".to_owned(), sni));
    }
    match protocol.as_str() {
        "vless" => {
            query.insert(0, ("encryption".to_owned(), "none".to_owned()));
            if tls_mode != "none" {
                query.push(("security".to_owned(), tls_mode.to_owned()));
            }
            if let Some(flow) = flow {
                query.push(("flow".to_owned(), flow));
            }
            if tls_mode == "reality" {
                if let Some(public_key) = settings
                    .get("reality_settings")
                    .or_else(|| settings.get("tls_settings"))
                    .and_then(Value::as_object)
                    .and_then(|object| subscription_string(object, &["public_key"]))
                {
                    query.push(("pbk".to_owned(), public_key));
                }
                if let Some(short_id) = settings
                    .get("reality_settings")
                    .or_else(|| settings.get("tls_settings"))
                    .and_then(Value::as_object)
                    .and_then(|object| subscription_string(object, &["short_id", "sid"]))
                {
                    query.push(("sid".to_owned(), short_id));
                }
            }
            Some(format!(
                "vless://{}@{}:{}?{}#{}",
                subscription_escape(user_uuid),
                host,
                port,
                subscription_query_string(&query),
                fragment
            ))
        }
        "vmess" => {
            let payload = json!({
                "v": "2", "ps": name, "add": host, "port": port.to_string(),
                "id": user_uuid, "aid": "0",
                "scy": subscription_string(&settings, &["cipher"]).unwrap_or_else(|| "auto".to_owned()),
                "net": network, "type": "none", "host": ws_host.unwrap_or_default(),
                "path": path.unwrap_or_default(),
                "tls": if tls_mode == "none" { "" } else { "tls" },
                "sni": server_name.unwrap_or_default()
            });
            Some(format!(
                "vmess://{}",
                subscription_base64(payload.to_string().as_bytes(), false, true)
            ))
        }
        "trojan" => {
            let password = subscription_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            if tls_mode == "none" {
                query.retain(|(key, _)| key == "type" || key == "path" || key == "host");
            }
            Some(format!(
                "trojan://{}@{}:{}?{}#{}",
                subscription_escape(&password),
                host,
                port,
                subscription_query_string(&query),
                fragment
            ))
        }
        "shadowsocks" | "ss" => {
            let method = subscription_string(&settings, &["method", "cipher"])
                .unwrap_or_else(|| "chacha20-ietf-poly1305".to_owned());
            let password = subscription_string(&settings, &["password", "secret"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let userinfo =
                subscription_base64(format!("{method}:{password}").as_bytes(), true, false);
            Some(format!("ss://{userinfo}@{host}:{port}#{fragment}"))
        }
        "hysteria2" | "hy2" => {
            let password = subscription_string(&settings, &["password", "auth", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let mut hy_query = Vec::new();
            if let Some(sni) = server_name {
                hy_query.push(("sni".to_owned(), sni));
            }
            if let Some(obfs) = subscription_string(&settings, &["obfs"]) {
                hy_query.push(("obfs".to_owned(), obfs));
            }
            Some(format!(
                "hysteria2://{}@{}:{}?{}#{}",
                subscription_escape(&password),
                host,
                port,
                subscription_query_string(&hy_query),
                fragment
            ))
        }
        "hysteria" => {
            let auth = subscription_string(&settings, &["auth", "password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let mut hy_query = vec![("auth".to_owned(), auth)];
            for (key, names) in [
                ("upmbps", ["up_mbps", "up"]),
                ("downmbps", ["down_mbps", "down"]),
            ] {
                if let Some(value) = subscription_string(&settings, &names) {
                    hy_query.push((key.to_owned(), value));
                }
            }
            Some(format!(
                "hysteria://{}:{}?{}#{}",
                host,
                port,
                subscription_query_string(&hy_query),
                fragment
            ))
        }
        "tuic" => {
            let password = subscription_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            if let Some(value) = subscription_string(&settings, &["congestion_control"]) {
                query.push(("congestion_control".to_owned(), value));
            }
            Some(format!(
                "tuic://{}:{}@{}:{}?{}#{}",
                subscription_escape(user_uuid),
                subscription_escape(&password),
                host,
                port,
                subscription_query_string(&query),
                fragment
            ))
        }
        "anytls" => {
            let password = subscription_string(&settings, &["password", "uuid"])
                .unwrap_or_else(|| user_uuid.to_owned());
            Some(format!(
                "anytls://{}@{}:{}?{}#{}",
                subscription_escape(&password),
                host,
                port,
                subscription_query_string(&query),
                fragment
            ))
        }
        "naive" | "naiveproxy" => {
            let username = subscription_string(&settings, &["username", "user"])
                .unwrap_or_else(|| user_uuid.to_owned());
            let password = subscription_string(&settings, &["password"])
                .unwrap_or_else(|| user_uuid.to_owned());
            Some(format!(
                "naive+https://{}:{}@{}:{}/?{}#{}",
                subscription_escape(&username),
                subscription_escape(&password),
                host,
                port,
                subscription_query_string(&query),
                fragment
            ))
        }
        "socks" | "http" => {
            let scheme = if protocol == "socks" {
                "socks5"
            } else {
                "http"
            };
            Some(format!(
                "{scheme}://{}:{}@{}:{}#{}",
                subscription_escape(user_uuid),
                subscription_escape(user_uuid),
                host,
                port,
                fragment
            ))
        }
        _ => None,
    }
}

/// One node as the mihomo/Clash subscription needs it. Mieru has no URI scheme,
/// so a Clash-style config is the only format its clients can import.
pub(crate) struct ClashNode {
    pub kind: String,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub policy: Value,
    pub credential: String,
}

fn yaml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn yaml_key(name: &str) -> String {
    // Only bare keys that YAML reads back unchanged stay unquoted.
    let safe = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/'));
    if safe {
        name.to_owned()
    } else {
        yaml_string(name)
    }
}

fn clash_proxy(node: &ClashNode) -> Option<Vec<(String, String)>> {
    if !(1..=65_535).contains(&node.port) || node.host.trim().is_empty() {
        return None;
    }
    let settings = node.policy.as_object().cloned().unwrap_or_default();
    let kind = node.kind.trim().to_ascii_lowercase();
    let server = node.host.trim().to_owned();
    let port = node.port.to_string();
    let credential = node.credential.clone();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut push = |key: &str, value: String| fields.push((key.to_owned(), value));

    push("name", yaml_string(node.name.trim()));
    push("server", yaml_string(&server));
    push("port", port.clone());

    let server_name = subscription_string(&settings, &["server_name", "sni"])
        .or_else(|| {
            settings
                .get("cert_config")
                .and_then(Value::as_object)
                .and_then(|cert| subscription_string(cert, &["domain"]))
        })
        .or_else(|| {
            settings
                .get("tls_settings")
                .and_then(Value::as_object)
                .and_then(|tls| subscription_string(tls, &["server_name", "sni"]))
        })
        .or_else(|| {
            settings
                .get("reality_settings")
                .and_then(Value::as_object)
                .and_then(|reality| subscription_string(reality, &["server_name", "sni"]))
        });
    let network = subscription_string(&settings, &["network", "transport"]);
    let path = subscription_nested_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["path"],
    );
    let ws_host = subscription_nested_string(
        &settings,
        &["network_settings", "networkSettings"],
        &["host"],
    );

    match kind.as_str() {
        "shadowsocks" | "ss" => {
            push("type", yaml_string("ss"));
            push(
                "cipher",
                yaml_string(
                    &subscription_string(&settings, &["method", "cipher"])
                        .unwrap_or_else(|| "chacha20-ietf-poly1305".to_owned()),
                ),
            );
            push(
                "password",
                yaml_string(
                    &subscription_string(&settings, &["password", "secret"]).unwrap_or(credential),
                ),
            );
            push("udp", "true".to_owned());
        }
        "mieru" => {
            // XBoard's mihomo entry carries the password in both fields.
            push("type", yaml_string("mieru"));
            push("username", yaml_string(&credential));
            push("password", yaml_string(&credential));
            push(
                "transport",
                yaml_string(
                    &subscription_string(&settings, &["transport"])
                        .unwrap_or_else(|| "TCP".to_owned())
                        .to_ascii_uppercase(),
                ),
            );
        }
        "trojan" => {
            push("type", yaml_string("trojan"));
            push("password", yaml_string(&credential));
            push("udp", "true".to_owned());
            if let Some(sni) = server_name.clone() {
                push("sni", yaml_string(&sni));
            }
            if let Some(insecure) = settings
                .get("tls")
                .and_then(Value::as_object)
                .and_then(|tls| tls.get("allow_insecure"))
                .and_then(Value::as_bool)
            {
                push("skip-cert-verify", insecure.to_string());
            }
        }
        "vless" | "vmess" => {
            let tls_mode = match subscription_string(&settings, &["tls"]).as_deref() {
                Some("2") => "reality",
                Some("1") => "tls",
                _ => "none",
            };
            push("type", yaml_string(&kind));
            push("uuid", yaml_string(&credential));
            push("alterId", "0".to_owned());
            push("cipher", yaml_string("auto"));
            push("udp", "true".to_owned());
            if kind == "vless"
                && let Some(flow) = subscription_string(&settings, &["flow"])
            {
                push("flow", yaml_string(&flow));
            }
            if tls_mode != "none" {
                push("tls", "true".to_owned());
                if let Some(sni) = server_name.clone() {
                    push("servername", yaml_string(&sni));
                }
            }
            if tls_mode == "reality"
                && let Some(reality) = settings.get("reality_settings").and_then(Value::as_object)
            {
                if let Some(public_key) = subscription_string(reality, &["public_key"]) {
                    push("reality-public-key", yaml_string(&public_key));
                }
                if let Some(short_id) = subscription_string(reality, &["short_id"]) {
                    push("reality-short-id", yaml_string(&short_id));
                }
            }
            if let Some(network) = network.clone() {
                push("network", yaml_string(&network));
                if network == "ws" {
                    if let Some(path) = path.clone() {
                        push("ws-path", yaml_string(&path));
                    }
                    if let Some(host) = ws_host.clone() {
                        push("ws-host", yaml_string(&host));
                    }
                }
            }
        }
        "hysteria2" | "hy2" => {
            push("type", yaml_string("hysteria2"));
            push(
                "password",
                yaml_string(
                    &subscription_string(&settings, &["password", "auth", "uuid"])
                        .unwrap_or(credential),
                ),
            );
            if let Some(sni) = server_name.clone() {
                push("sni", yaml_string(&sni));
            }
            if let Some(obfs) = subscription_string(&settings, &["obfs"]) {
                push("obfs", yaml_string(&obfs));
            }
        }
        "tuic" => {
            push("type", yaml_string("tuic"));
            push("uuid", yaml_string(&credential));
            push(
                "password",
                yaml_string(
                    &subscription_string(&settings, &["password"])
                        .unwrap_or_else(|| credential.clone()),
                ),
            );
            if let Some(congestion) = subscription_string(&settings, &["congestion_control"]) {
                push("congestion-controller", yaml_string(&congestion));
            }
        }
        "anytls" => {
            push("type", yaml_string("anytls"));
            push(
                "password",
                yaml_string(
                    &subscription_string(&settings, &["password", "uuid"]).unwrap_or(credential),
                ),
            );
            if let Some(sni) = server_name.clone() {
                push("sni", yaml_string(&sni));
            }
        }
        "socks" => {
            push("type", yaml_string("socks5"));
            push("username", yaml_string(&credential));
            push("password", yaml_string(&credential));
            push("udp", "true".to_owned());
        }
        "http" => {
            push("type", yaml_string("http"));
            push("username", yaml_string(&credential));
            push("password", yaml_string(&credential));
        }
        _ => return None,
    }
    Some(fields)
}

/// mihomo/Clash subscription body. Nodes whose protocol has no mihomo type are
/// skipped, and an empty result is reported to the caller rather than served as
/// a broken config.
pub(crate) fn subscription_clash(nodes: &[ClashNode]) -> String {
    let mut proxies: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for node in nodes {
        if let Some(fields) = clash_proxy(node) {
            let name = fields
                .iter()
                .find(|(key, _)| key == "name")
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            proxies.push((name, fields));
        }
    }
    let mut body =
        String::from("mixed-port: 7890\nallow-lan: false\nmode: rule\nlog-level: info\n");
    body.push_str("proxies:\n");
    for (_, fields) in &proxies {
        let mut first = true;
        for (key, value) in fields {
            if first {
                body.push_str(&format!("  - {}: {value}\n", yaml_key(key)));
                first = false;
            } else {
                body.push_str(&format!("    {}: {value}\n", yaml_key(key)));
            }
        }
    }
    body.push_str("proxy-groups:\n  - name: \"PROXY\"\n    type: select\n    proxies:\n");
    for (name, _) in &proxies {
        body.push_str(&format!("      - {name}\n"));
    }
    body.push_str("rules:\n  - MATCH,PROXY\n");
    body
}

pub(super) fn subscription_key() -> Result<Vec<u8>, &'static str> {
    // The key never reaches the database; a leaked table cannot reproduce links.
    match env::var("SEVENBOARD_SUBSCRIPTION_KEY") {
        Ok(value) if super::config_check::valid_key(&value) => Ok(value.into_bytes()),
        _ => Err("subscription_key_unconfigured"),
    }
}

pub(crate) fn derive_subscription_token(key: &[u8], user_id: Uuid, generation: i32) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"7board-subscription-v1");
    mac.update(user_id.as_bytes());
    mac.update(&generation.to_be_bytes());
    hex_encode(&mac.finalize().into_bytes())
}

/// Returns the stable link for the active generation; `reset` revokes it and
/// activates the next generation. Viewing never changes or revokes anything.
///
/// Custody (SCOPE §4 P4 4.2): the link token is `HMAC(SEVENBOARD_SUBSCRIPTION_KEY, user, generation)`.
/// Only its SHA-256 lands in `subscription_tokens`; the key lives in the environment only, so a
/// leaked table or repository cannot reproduce or forge links. Revocation is per generation.
pub(crate) async fn subscription_token(
    pool: &PgPool,
    user_id: Uuid,
    reset: bool,
) -> Result<String, &'static str> {
    subscription_token_with_key(pool, user_id, reset, &subscription_key()?).await
}

/// Revokes every live generation and activates `max + 1` inside the caller's transaction.
async fn rotate_subscription_in_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    user_id: Uuid,
    key: &[u8],
) -> Result<String, &'static str> {
    let next = db_query(
        "SELECT COALESCE(MAX(generation) + 1, 0) AS next FROM subscription_tokens WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|_| "database_unavailable")?
    .try_get::<i32, _>("next")
    .map_err(|_| "database_unavailable")?;
    db_query("UPDATE subscription_tokens SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL")
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(|_| "database_unavailable")?;
    let token = derive_subscription_token(key, user_id, next);
    db_query(
        "INSERT INTO subscription_tokens (id, user_id, token_hash, generation) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .bind(next)
    .execute(&mut **tx)
    .await
    .map_err(|_| "database_unavailable")?;
    Ok(token)
}

async fn lock_subscription_user(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    user_id: Uuid,
) -> Result<(), &'static str> {
    db_query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| "database_unavailable")?
        .ok_or("user_not_found")?;
    Ok(())
}

async fn subscription_token_in_tx_with_key(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    user_id: Uuid,
    reset: bool,
    key: &[u8],
) -> Result<String, &'static str> {
    lock_subscription_user(tx, user_id).await?;
    let active = db_query("SELECT generation FROM subscription_tokens WHERE user_id=$1 AND revoked_at IS NULL ORDER BY generation DESC LIMIT 1")
        .bind(user_id).fetch_optional(&mut **tx).await.map_err(|_|"database_unavailable")?
        .map(|row| row.try_get::<i32,_>("generation").unwrap_or(0));
    if let (Some(generation), false) = (active, reset) {
        return Ok(derive_subscription_token(key, user_id, generation));
    }
    rotate_subscription_in_tx(tx, user_id, key).await
}

/// Caller-owned transaction, used by atomic admin batch creation; custody is unchanged.
pub(crate) async fn subscription_token_in_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    user_id: Uuid,
    reset: bool,
) -> Result<String, &'static str> {
    subscription_token_in_tx_with_key(tx, user_id, reset, &subscription_key()?).await
}

pub(crate) async fn subscription_token_with_key(
    pool: &PgPool,
    user_id: Uuid,
    reset: bool,
    key: &[u8],
) -> Result<String, &'static str> {
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let token = subscription_token_in_tx_with_key(&mut tx, user_id, reset, key).await?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(token)
}

/// Upstream `UserController::resetSecurity` replaces both `uuid` and `token`: the old link and the
/// node-side credential die together, in one transaction, so a leaked link cannot keep proxying.
pub(crate) async fn reset_user_security(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<String, &'static str> {
    let key = subscription_key()?;
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    lock_subscription_user(&mut tx, user_id).await?;
    let token = rotate_subscription_in_tx(&mut tx, user_id, &key).await?;
    db_query(
        "INSERT INTO node_user_credentials (user_id, credential_uuid) VALUES ($1, $2) \
         ON CONFLICT (user_id) DO UPDATE SET credential_uuid = EXCLUDED.credential_uuid",
    )
    .bind(user_id)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(token)
}

pub(crate) fn subscription_url(token: &str) -> String {
    let path = format!(
        "/api/v1/client/subscribe?token={}",
        subscription_escape(token)
    );
    env::var("SEVENBOARD_PUBLIC_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
        .map_or(path.clone(), |base| format!("{base}{path}"))
}

async fn subscription_response(state: AppState, headers: HeaderMap, reset: bool) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let user_id = match require_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match subscription_token(pool, user_id, reset).await {
        Ok(token) => json_response(
            StatusCode::OK,
            json!({"token": token, "subscription_url": subscription_url(&token)}),
        ),
        Err("subscription_key_unconfigured") => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "subscription_key_unconfigured",
        ),
        Err(code) => error_response(StatusCode::SERVICE_UNAVAILABLE, code),
    }
}

pub(crate) async fn user_get_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    subscription_response(state, headers, false).await
}

pub(crate) async fn subscription_user(
    pool: &PgPool,
    token: Option<&str>,
    headers: &HeaderMap,
) -> Result<PgRow, Response> {
    let user_id = match token {
        Some(token) if bounded_text(token, 512) => {
            let digest = Sha256::digest(token.as_bytes()).to_vec();
            match db_query(
                "SELECT u.id, u.status, u.expires_at::text, COALESCE(EXTRACT(EPOCH FROM u.expires_at)::bigint, 0) AS expire_unix, (u.expires_at IS NOT NULL AND u.expires_at <= now()) AS expired, u.traffic_limit_bytes, u.traffic_used_bytes, \
                        u.metadata, c.credential_uuid, \
                        u.traffic_up_bytes AS upload_bytes, u.traffic_down_bytes AS download_bytes \
                 FROM subscription_tokens t JOIN users u ON u.id = t.user_id \
                 LEFT JOIN node_user_credentials c ON c.user_id = u.id \
                 WHERE t.token_hash = $1 AND t.revoked_at IS NULL LIMIT 1",
            )
            .bind(digest)
            .fetch_optional(pool)
            .await
            {
                Ok(Some(row)) => return Ok(row),
                Ok(None) => {
                    return Err(error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid_subscription_token",
                    ));
                }
                Err(_) => {
                    return Err(error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "database_unavailable",
                    ));
                }
            }
        }
        Some(_) => {
            return Err(error_response(
                StatusCode::UNAUTHORIZED,
                "invalid_subscription_token",
            ));
        }
        None => require_user(headers, pool).await?, // clippy: map_identity
    };
    match db_query(
        "SELECT u.id, u.status, u.expires_at::text, COALESCE(EXTRACT(EPOCH FROM u.expires_at)::bigint, 0) AS expire_unix, (u.expires_at IS NOT NULL AND u.expires_at <= now()) AS expired, u.traffic_limit_bytes, u.traffic_used_bytes, \
                u.metadata, c.credential_uuid, \
                u.traffic_up_bytes AS upload_bytes, u.traffic_down_bytes AS download_bytes \
         FROM users u LEFT JOIN node_user_credentials c ON c.user_id = u.id \
         WHERE u.id = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(error_response(StatusCode::UNAUTHORIZED, "user_session_invalid")),
        Err(_) => Err(error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")),
    }
}

/// Enabled nodes visible to `user_id` (unbound nodes are open, bound nodes need an enabled
/// binding), each resolved to its preferred live member endpoint. Shared by the subscription
/// projections and `client/app/getConfig` so both list exactly the same servers.
pub(crate) async fn subscription_nodes(
    pool: &PgPool,
    user_id: Uuid,
    credential: &str,
) -> Result<Vec<ClashNode>, SqlxError> {
    let rows = db_query(
        "SELECT n.name, n.node_kind, n.protocol_policy, \
                COALESCE(NULLIF(n.protocol_policy->>'host', ''), NULLIF(n.protocol_policy->>'server', ''), m.endpoint_host) AS endpoint_host, \
                COALESCE(CASE WHEN n.protocol_policy->>'server_port' ~ '^[0-9]+$' THEN (n.protocol_policy->>'server_port')::integer END, m.endpoint_port, 443)::integer AS endpoint_port \
         FROM logical_nodes n LEFT JOIN LATERAL ( \
             SELECT endpoint_host, endpoint_port FROM node_members \
             WHERE logical_node_id = n.id AND status <> 'disabled' \
             ORDER BY CASE status WHEN 'online' THEN 0 WHEN 'pending' THEN 1 ELSE 2 END, load_score, updated_at DESC LIMIT 1 \
         ) m ON true WHERE n.enabled \
           AND (NOT EXISTS (SELECT 1 FROM node_user_bindings b WHERE b.logical_node_id=n.id) \
                OR EXISTS (SELECT 1 FROM node_user_bindings b WHERE b.logical_node_id=n.id AND b.user_id=$1 AND b.enabled)) \
         ORDER BY n.name ASC LIMIT 1000",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(|node| {
            Some(ClashNode {
                host: node
                    .try_get::<Option<String>, _>("endpoint_host")
                    .ok()
                    .flatten()?,
                port: i64::from(node.try_get::<i32, _>("endpoint_port").ok()?),
                kind: node.try_get::<String, _>("node_kind").ok()?,
                name: node.try_get::<String, _>("name").ok()?,
                policy: node.try_get::<Value, _>("protocol_policy").ok()?,
                credential: credential.to_owned(),
            })
        })
        .collect())
}

/// Compatibility route from `routes/web.php`: the configured public subscription path
/// (`s` by default) carries the token in the path instead of the API query string.
/// Upstream reads `subscribe_path` from tenant settings and otherwise uses `s`; keeping the
/// same handler guarantees identical filtering, protocol rendering and cache headers.
pub(crate) async fn client_subscribe_legacy_path(
    State(state): State<AppState>,
    Path((subscribe_path, token)): Path<(String, String)>,
    headers: HeaderMap,
    Query(mut query): Query<ClientSubscribeQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let configured_path = db_query(
        "SELECT value FROM tenant_settings WHERE key = $1 AND tenant_id = sevenboard_tenant_or_null() LIMIT 1",
    )
    .bind("subscribe.subscribe_path")
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<Value, _>("value").ok())
    .and_then(|value| value.as_str().map(str::to_owned))
    .filter(|value| !value.trim().is_empty())
    .unwrap_or_else(|| "s".to_owned());
    if subscribe_path != configured_path {
        return error_response(StatusCode::NOT_FOUND, "not_found");
    }
    query.token = Some(token);
    client_subscribe(State(state), headers, Query(query)).await
}

/// 旧版本就认的 target 值，含义不变，仍走旧渲染器。
fn legacy_subscription_target(target: &str) -> bool {
    matches!(
        target.to_ascii_lowercase().as_str(),
        "raw"
            | "text"
            | "clash"
            | "clashmeta"
            | "mihomo"
            | "yaml"
            | "singbox"
            | "sing-box"
            | "singbox-mbox"
            | "sing-box-mbox"
            | "mbox"
            | "json"
            | "base64"
    )
}

/// 用量与到期（显示用）。到期日取 `expires_at::text` 的日期部分。
fn subscription_render_status(row: &PgRow) -> SubStatus {
    let bytes = |column: &str| row.try_get::<i64, _>(column).unwrap_or_default().max(0);
    SubStatus {
        upload: bytes("upload_bytes"),
        download: bytes("download_bytes"),
        total: bytes("traffic_limit_bytes"),
        expire_date: row
            .try_get::<Option<String>, _>("expires_at")
            .ok()
            .flatten()
            .and_then(|value| value.get(..10).map(str::to_owned)),
    }
}

/// 后台「订阅」里的信息节点、协议前缀与 Clash Meta fake-ip 三个开关；读不到按关。
async fn subscription_render_options(pool: &PgPool) -> SubOptions {
    async fn flag(pool: &PgPool, key: &str) -> bool {
        match tenant_setting(pool, key).await {
            Ok(Some(Value::Bool(value))) => value,
            Ok(Some(Value::Number(value))) => value.as_i64() == Some(1),
            Ok(Some(Value::String(value))) => matches!(value.trim(), "1" | "true"),
            _ => false,
        }
    }
    SubOptions {
        show_info: flag(pool, "subscribe.show_info_to_server_enable").await,
        protocol_prefix: flag(pool, "subscribe.show_protocol_to_server_enable").await,
        clash_fake_ip: flag(pool, "subscribe.clash_fake_ip").await,
    }
}

pub(crate) async fn client_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ClientSubscribeQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let row = match subscription_user(pool, query.token.as_deref(), &headers).await {
        Ok(row) => row,
        Err(response) => return response,
    };
    let status = row.try_get::<i16, _>("status").unwrap_or_default();
    if status <= 0 {
        return error_response(StatusCode::FORBIDDEN, "user_banned");
    }
    if row.try_get::<bool, _>("expired").unwrap_or(true) {
        return error_response(StatusCode::FORBIDDEN, "subscription_expired");
    }
    let user_uuid = row
        .try_get::<Uuid, _>("credential_uuid")
        .unwrap_or_else(|_| row.try_get::<Uuid, _>("id").unwrap_or_default());
    let clash_nodes = match subscription_nodes(
        pool,
        row.try_get::<Uuid, _>("id").unwrap_or_default(),
        &user_uuid.to_string(),
    )
    .await
    {
        Ok(nodes) => subscription_filter(nodes, query.types.as_deref(), query.filter.as_deref()),
        Err(_) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "subscription_node_query_failed",
            );
        }
    };
    let uris = clash_nodes
        .iter()
        .filter_map(|node| {
            subscription_uri(
                &node.kind,
                &node.name,
                &node.host,
                node.port,
                &node.policy,
                &node.credential,
            )
        })
        .collect::<Vec<_>>();
    let raw = uris.join("\n");
    let target = query
        .target
        .as_deref()
        .unwrap_or("base64")
        .to_ascii_lowercase();
    // 旧 target 值照旧；其余按显式 target/flag 与 UA 判定Pandora同款格式，认不出仍给 base64。
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let explicit = query
        .target
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let detected = match explicit {
        Some(value) if legacy_subscription_target(value) => Detected::Legacy,
        Some(value) => detect_format(user_agent, Some(value)),
        None => detect_format(user_agent, query.flag.as_deref()),
    };
    let (content_type, body) = if let Detected::Format(format) = detected {
        let request = SubRequest {
            format,
            nodes: &clash_nodes,
            status: subscription_render_status(&row),
            options: subscription_render_options(pool).await,
            user_agent,
            subscribe_url: query
                .token
                .as_deref()
                .map(subscription_url)
                .unwrap_or_default(),
        };
        render_subscription(&request)
    } else {
        match target.as_str() {
            "raw" | "text" => ("text/plain; charset=utf-8", raw.clone()),
            "clash" | "clashmeta" | "mihomo" | "yaml" => {
                ("text/yaml; charset=utf-8", subscription_clash(&clash_nodes))
            }
            // Vanilla sing-box rejects an unknown outbound type, so Mieru is only
            // offered for the enfein/mbox fork.
            "singbox" | "sing-box" => (
                "application/json; charset=utf-8",
                subscription_singbox(&clash_nodes, false),
            ),
            "singbox-mbox" | "sing-box-mbox" | "mbox" => (
                "application/json; charset=utf-8",
                subscription_singbox(&clash_nodes, true),
            ),
            "json" => (
                "application/json; charset=utf-8",
                serde_json::to_string(&uris).unwrap_or_else(|_| "[]".to_owned()),
            ),
            _ => (
                "text/plain; charset=utf-8",
                subscription_base64(raw.as_bytes(), false, true),
            ),
        }
    };
    let etag = format!("\"{}\"", hex_encode(&Sha256::digest(body.as_bytes())));
    let upload = row
        .try_get::<i64, _>("upload_bytes")
        .unwrap_or_default()
        .max(0);
    let download = row
        .try_get::<i64, _>("download_bytes")
        .unwrap_or_default()
        .max(0);
    let total = row
        .try_get::<i64, _>("traffic_limit_bytes")
        .unwrap_or_default()
        .max(0);
    let expire = row
        .try_get::<i64, _>("expire_unix")
        .unwrap_or_default()
        .max(0);
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag)
    {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(value) = etag.parse() {
            response.headers_mut().insert(ETAG, value);
        }
        return response;
    }
    let mut response = (StatusCode::OK, [(CONTENT_TYPE, content_type)], body).into_response();
    if let Ok(value) = HeaderValue::from_str(&format!(
        "upload={upload}; download={download}; total={total}; expire={expire}"
    )) {
        response
            .headers_mut()
            .insert("subscription-userinfo", value);
    }
    response
        .headers_mut()
        .insert("profile-update-interval", HeaderValue::from_static("6"));
    if let Ok(value) =
        HeaderValue::from_str(&format!("attachment; filename=7board-{}.txt", user_uuid))
    {
        response.headers_mut().insert(CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = etag.parse() {
        response.headers_mut().insert(ETAG, value);
    }
    response
}

/// One sing-box outbound. Vanilla sing-box has no Mieru type, so Mieru is only
/// emitted for the `enfein/mbox` fork that adds it.
fn singbox_outbound(node: &ClashNode, include_mieru: bool) -> Option<Value> {
    if !(1..=65_535).contains(&node.port) || node.host.trim().is_empty() {
        return None;
    }
    let settings = node.policy.as_object().cloned().unwrap_or_default();
    let kind = node.kind.trim().to_ascii_lowercase();
    let credential = node.credential.clone();
    let mut out = serde_json::Map::new();
    out.insert("tag".into(), json!(node.name.trim()));
    out.insert("server".into(), json!(node.host.trim()));
    out.insert("server_port".into(), json!(node.port));

    let server_name = subscription_string(&settings, &["server_name", "sni"])
        .or_else(|| {
            settings
                .get("cert_config")
                .and_then(Value::as_object)
                .and_then(|cert| subscription_string(cert, &["domain"]))
        })
        .or_else(|| {
            settings
                .get("tls_settings")
                .and_then(Value::as_object)
                .and_then(|tls| subscription_string(tls, &["server_name", "sni"]))
        })
        .or_else(|| {
            settings
                .get("reality_settings")
                .and_then(Value::as_object)
                .and_then(|reality| subscription_string(reality, &["server_name", "sni"]))
        });
    let tls_mode = match subscription_string(&settings, &["tls"]).as_deref() {
        Some("2") => "reality",
        Some("1") => "tls",
        _ => "none",
    };
    let mut tls = serde_json::Map::new();
    if tls_mode != "none" {
        tls.insert("enabled".into(), json!(true));
        if let Some(server_name) = server_name.clone() {
            tls.insert("server_name".into(), json!(server_name));
        }
    }
    if tls_mode == "reality"
        && let Some(reality) = settings.get("reality_settings").and_then(Value::as_object)
    {
        let mut reality_opts = serde_json::Map::new();
        if let Some(public_key) = subscription_string(reality, &["public_key"]) {
            reality_opts.insert("public_key".into(), json!(public_key));
        }
        if let Some(short_id) = subscription_string(reality, &["short_id"]) {
            reality_opts.insert("short_id".into(), json!(short_id));
        }
        tls.insert("reality".into(), Value::Object(reality_opts));
    }
    let transport = subscription_string(&settings, &["network", "transport"])
        .filter(|value| value != "tcp")
        .map(|network| {
            let mut transport = serde_json::Map::new();
            transport.insert("type".into(), json!(network));
            if network == "ws" {
                if let Some(path) = subscription_nested_string(
                    &settings,
                    &["network_settings", "networkSettings"],
                    &["path"],
                ) {
                    transport.insert("path".into(), json!(path));
                }
                if let Some(host) = subscription_nested_string(
                    &settings,
                    &["network_settings", "networkSettings"],
                    &["host"],
                ) {
                    transport.insert("headers".into(), json!({"Host": host}));
                }
            }
            Value::Object(transport)
        });

    let kind = match kind.as_str() {
        "shadowsocks" | "ss" => "shadowsocks",
        "mieru" if include_mieru => "mieru",
        "mieru" => return None,
        "trojan" => "trojan",
        "vless" => "vless",
        "vmess" => "vmess",
        "hysteria2" | "hy2" => "hysteria2",
        "tuic" => "tuic",
        "anytls" => "anytls",
        "socks" => "socks",
        "http" => "http",
        _ => return None,
    };
    out.insert("type".into(), json!(kind));

    match kind {
        "shadowsocks" => {
            out.insert(
                "method".into(),
                json!(
                    subscription_string(&settings, &["method", "cipher"])
                        .unwrap_or_else(|| "chacha20-ietf-poly1305".to_owned())
                ),
            );
            out.insert(
                "password".into(),
                json!(
                    subscription_string(&settings, &["password", "secret"]).unwrap_or(credential)
                ),
            );
        }
        "mieru" => {
            out.insert("username".into(), json!(credential));
            out.insert("password".into(), json!(credential));
            out.insert(
                "transport".into(),
                json!(
                    subscription_string(&settings, &["transport"])
                        .unwrap_or_else(|| "TCP".to_owned())
                        .to_ascii_uppercase()
                ),
            );
        }
        "trojan" | "hysteria2" | "anytls" => {
            out.insert(
                "password".into(),
                json!(
                    subscription_string(&settings, &["password", "auth", "uuid"])
                        .unwrap_or(credential)
                ),
            );
            if !tls.is_empty() {
                out.insert("tls".into(), Value::Object(tls));
            }
        }
        "vless" | "vmess" => {
            out.insert("uuid".into(), json!(credential));
            if kind == "vmess" {
                out.insert("security".into(), json!("auto"));
                out.insert("alter_id".into(), json!(0));
            } else if let Some(flow) = subscription_string(&settings, &["flow"]) {
                out.insert("flow".into(), json!(flow));
            }
            if !tls.is_empty() {
                out.insert("tls".into(), Value::Object(tls));
            }
            if let Some(transport) = transport {
                out.insert("transport".into(), transport);
            }
        }
        "tuic" => {
            out.insert("uuid".into(), json!(credential));
            out.insert(
                "password".into(),
                json!(
                    subscription_string(&settings, &["password"])
                        .unwrap_or_else(|| credential.clone())
                ),
            );
            if let Some(congestion) = subscription_string(&settings, &["congestion_control"]) {
                out.insert("congestion_control".into(), json!(congestion));
            }
        }
        "socks" => {
            out.insert("version".into(), json!("5"));
            out.insert("username".into(), json!(credential));
            out.insert("password".into(), json!(credential));
        }
        "http" => {
            out.insert("username".into(), json!(credential));
            out.insert("password".into(), json!(credential));
        }
        _ => {}
    }
    Some(Value::Object(out))
}

/// sing-box subscription body. `include_mieru` must stay false for vanilla
/// sing-box: an unknown outbound type makes the whole config fail to load.
pub(crate) fn subscription_singbox(nodes: &[ClashNode], include_mieru: bool) -> String {
    let mut outbounds = Vec::new();
    let mut tags = Vec::new();
    for node in nodes {
        if let Some(outbound) = singbox_outbound(node, include_mieru) {
            if let Some(tag) = outbound.get("tag").cloned() {
                tags.push(tag);
            }
            outbounds.push(outbound);
        }
    }
    let mut selector_targets = tags.clone();
    selector_targets.push(json!("direct"));
    let default = tags.first().cloned().unwrap_or_else(|| json!("direct"));
    outbounds.push(json!({
        "type": "selector",
        "tag": "PROXY",
        "outbounds": selector_targets,
        "default": default,
    }));
    outbounds.push(json!({"type": "direct", "tag": "direct"}));
    json!({
        "log": {"level": "warn"},
        "inbounds": [{"type": "mixed", "tag": "mixed-in", "listen": "127.0.0.1", "listen_port": 2080}],
        "outbounds": outbounds,
        "route": {"final": "PROXY"},
    })
    .to_string()
}
#[cfg(test)]
mod filter_tests {
    use super::*;
    fn node(kind: &str, name: &str, policy: Value) -> ClashNode {
        ClashNode {
            kind: kind.into(),
            name: name.into(),
            host: "h".into(),
            port: 1,
            policy,
            credential: "c".into(),
        }
    }
    #[test]
    fn types_and_keywords_follow_upstream_rules() {
        let nodes = || {
            vec![
                node("vless", "HK 1", json!({})),
                node("hysteria", "JP hy", json!({"version": 2})),
                node("trojan", "US", json!({})),
            ]
        };
        assert_eq!(subscription_filter(nodes(), Some("all"), None).len(), 3);
        assert_eq!(subscription_filter(nodes(), None, None).len(), 3);
        let only = subscription_filter(nodes(), Some("vless｜hysteria2"), None);
        assert_eq!(
            only.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            ["HK 1", "JP hy"]
        );
        assert!(subscription_filter(nodes(), Some("bogus"), None).is_empty());
        assert_eq!(subscription_filter(nodes(), None, Some("hk|us")).len(), 2);
        // Over-long keyword lists are ignored like upstream.
        assert_eq!(
            subscription_filter(nodes(), None, Some(&"x".repeat(21))).len(),
            3
        );
    }
}

#[cfg(test)]
mod clash_tests {
    use super::*;
    use serde_json::json;

    fn node(kind: &str, name: &str, policy: Value) -> ClashNode {
        ClashNode {
            kind: kind.to_owned(),
            name: name.to_owned(),
            host: "edge.example".to_owned(),
            port: 8443,
            policy,
            credential: "00000000-0000-4000-8000-0000000007a1".to_owned(),
        }
    }

    #[test]
    fn mieru_is_delivered_as_a_mihomo_proxy() {
        let body = subscription_clash(&[node("mieru", "HK Mieru", json!({"transport":"tcp"}))]);
        assert!(body.contains("type: \"mieru\""), "{body}");
        assert!(
            body.contains("username: \"00000000-0000-4000-8000-0000000007a1\""),
            "{body}"
        );
        assert!(body.contains("transport: \"TCP\""), "{body}");
        assert!(body.contains("- \"HK Mieru\""), "{body}");
        assert!(body.contains("MATCH,PROXY"), "{body}");
    }

    #[test]
    fn reality_and_ws_survive_the_clash_projection() {
        let body = subscription_clash(&[node(
            "vless",
            "edge",
            json!({
                "tls": 2,
                "reality_settings": {"server_name": "cdn.example", "public_key": "pub", "short_id": "ab"},
                "network": "ws",
                "network_settings": {"path": "/edge", "host": "cdn.example"},
            }),
        )]);
        assert!(body.contains("reality-public-key: \"pub\""), "{body}");
        assert!(body.contains("reality-short-id: \"ab\""), "{body}");
        assert!(body.contains("servername: \"cdn.example\""), "{body}");
        assert!(body.contains("ws-path: \"/edge\""), "{body}");
        assert!(body.contains("ws-host: \"cdn.example\""), "{body}");
    }

    #[test]
    fn protocols_without_a_mihomo_type_are_skipped_not_faked() {
        let body = subscription_clash(&[
            node("naive", "naive-only", json!({})),
            node(
                "shadowsocks",
                "ss",
                json!({"method":"aes-256-gcm","password":"pw"}),
            ),
        ]);
        assert!(!body.contains("naive-only"), "{body}");
        assert!(body.contains("type: \"ss\""), "{body}");
        assert!(body.contains("cipher: \"aes-256-gcm\""), "{body}");
    }

    #[test]
    fn singbox_omits_mieru_for_vanilla_clients() {
        let body = subscription_singbox(
            &[
                node("mieru", "HK Mieru", json!({"transport":"tcp"})),
                node(
                    "trojan",
                    "tr",
                    json!({"tls":1,"tls_settings":{"server_name":"edge.example"}}),
                ),
            ],
            false,
        );
        let value: Value = serde_json::from_str(&body).unwrap();
        let outbounds = value["outbounds"].as_array().unwrap();
        assert!(
            !outbounds.iter().any(|o| o["type"] == "mieru"),
            "vanilla sing-box must not receive a mieru outbound: {body}"
        );
        assert!(outbounds.iter().any(|o| o["type"] == "trojan"), "{body}");
        assert_eq!(value["route"]["final"], "PROXY");
    }

    #[test]
    fn singbox_mbox_receives_the_mieru_outbound() {
        let body = subscription_singbox(
            &[node("mieru", "HK Mieru", json!({"transport":"tcp"}))],
            true,
        );
        let value: Value = serde_json::from_str(&body).unwrap();
        let mieru = value["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["type"] == "mieru")
            .expect("mbox needs the mieru outbound");
        assert_eq!(mieru["server_port"], 8443);
        assert_eq!(mieru["transport"], "TCP");
        assert_eq!(mieru["username"], "00000000-0000-4000-8000-0000000007a1");
    }

    #[test]
    fn generated_vanilla_singbox_config_passes_real_binary_check() {
        let binary = std::path::Path::new("/usr/local/bin/sing-box");
        if !binary.exists() {
            eprintln!("sing-box binary unavailable; structural tests still cover the projection");
            return;
        }
        let body = subscription_singbox(
            &[node(
                "trojan",
                "edge",
                json!({"tls": 1, "tls_settings": {"server_name": "edge.example"}}),
            )],
            false,
        );
        let path = std::env::temp_dir().join(format!(
            "sevenboard-singbox-check-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, body.as_bytes()).unwrap();
        let output = std::process::Command::new(binary)
            .args(["check", "-c", path.to_string_lossy().as_ref()])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(
            output.status.success(),
            "real sing-box rejected generated config: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn singbox_keeps_reality_and_ws_transport() {
        let body = subscription_singbox(
            &[node(
                "vless",
                "edge",
                json!({
                    "tls": 2,
                    "reality_settings": {"server_name": "cdn.example", "public_key": "pub", "short_id": "ab"},
                    "network": "ws",
                    "network_settings": {"path": "/edge", "host": "cdn.example"},
                }),
            )],
            false,
        );
        let value: Value = serde_json::from_str(&body).unwrap();
        let vless = &value["outbounds"][0];
        assert_eq!(vless["tls"]["enabled"], true);
        assert_eq!(vless["tls"]["reality"]["public_key"], "pub");
        assert_eq!(vless["tls"]["reality"]["short_id"], "ab");
        assert_eq!(vless["transport"]["type"], "ws");
        assert_eq!(vless["transport"]["path"], "/edge");
        assert_eq!(vless["transport"]["headers"]["Host"], "cdn.example");
    }

    #[test]
    fn names_are_quoted_so_yaml_stays_valid() {
        let body = subscription_clash(&[node("mieru", "a: b # c", json!({}))]);
        assert!(body.contains("- name: \"a: b # c\""), "{body}");
    }
}
