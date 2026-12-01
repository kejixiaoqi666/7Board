//! Canonical protocol registry.
//!
//! Every place that needs to know what a node protocol is (creation
//! validation, the admin catalog, secret redaction, the 7Node runtime name)
//! reads this table instead of keeping its own list. `docs/PROTOCOL_SPEC.md`
//! is the human-readable form; keep the two in step.

use serde_json::{Value, json};

pub const SPEC_VERSION: u32 = 2;

/// Hysteria2 uses Mbps values in the panel wire model. Zero means that the
/// server does not advertise a bandwidth limit; values are deliberately
/// bounded before they can reach a node process.
pub const MAX_HYSTERIA_MBPS: i64 = 1_000_000;

pub struct Protocol {
    pub kind: &'static str,
    pub label: &'static str,
    /// Accepted `network` values. `None` means the protocol has no stream
    /// transport choice and the field is not checked.
    pub networks: Option<&'static [&'static str]>,
    /// Has a sing-box inbound builder in xbord-node-v3 (all 11 do).
    pub go: bool,
    /// Has an xray inbound builder. Hysteria via xray is v2-only.
    pub xray: bool,
    /// Accepted by the Rust 7Node `NodeSpec`.
    pub rust: bool,
}

const STREAM_NETWORKS: &[&str] = &[
    "tcp",
    "ws",
    "grpc",
    "httpupgrade",
    "h2",
    "http",
    "http2",
    "xhttp",
    "splithttp",
];

/// DNS provider names accepted for `cert_config.cert_mode = "dns"`, from
/// `xbord-node-v3 internal/cert/dnsproviders` (canonical name first, aliases
/// after; matched case-insensitively).
pub const DNS_PROVIDERS: &[&str] = &[
    "cloudflare",
    "cf",
    "alidns",
    "aliyun",
    "tencentcloud",
    "tencent",
    "route53",
    "aws",
    "godaddy",
    "namecheap",
    "namesilo",
    "digitalocean",
    "do",
    "linode",
    "hetzner",
    "gandi",
    "porkbun",
    "netlify",
    "azure",
    "googleclouddns",
    "gcp",
    "gcloud",
    "huaweicloud",
    "huawei",
    "bunny",
    "duckdns",
    "ovh",
    "vultr",
    "desec",
];

/// Accepted `network` values per kernel. `xhttp`/`splithttp` are sing-box
/// unsupported and force the xray kernel (`ResolveKernelForTransport`).
pub const XRAY_NETWORKS: &[&str] = &[
    "tcp",
    "ws",
    "grpc",
    "httpupgrade",
    "h2",
    "http",
    "http2",
    "xhttp",
    "splithttp",
];
pub const SINGBOX_NETWORKS: &[&str] = &["tcp", "ws", "grpc", "httpupgrade", "h2", "http", "http2"];

/// Order matches the XBoard protocol dropdown.
pub const PROTOCOLS: &[Protocol] = &[
    Protocol {
        kind: "shadowsocks",
        label: "Shadowsocks",
        networks: None,
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "vmess",
        label: "VMess",
        networks: Some(STREAM_NETWORKS),
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "trojan",
        label: "Trojan",
        networks: Some(STREAM_NETWORKS),
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "hysteria",
        label: "Hysteria",
        networks: None,
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "vless",
        label: "VLess",
        networks: Some(STREAM_NETWORKS),
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "tuic",
        label: "TUIC",
        networks: None,
        go: true,
        xray: false,
        rust: true,
    },
    Protocol {
        kind: "socks",
        label: "SOCKS",
        networks: None,
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "naive",
        label: "Naive",
        networks: None,
        go: true,
        xray: false,
        rust: true,
    },
    Protocol {
        kind: "http",
        label: "HTTP",
        networks: None,
        go: true,
        xray: true,
        rust: true,
    },
    Protocol {
        kind: "mieru",
        label: "Mieru",
        networks: None,
        go: true,
        xray: false,
        // 7Node now links a native Rust Mieru implementation (TCP transport).
        rust: true,
    },
    Protocol {
        kind: "anytls",
        label: "AnyTLS",
        networks: None,
        go: true,
        xray: false,
        rust: true,
    },
];

/// Top-level `protocol_policy` keys valid for every protocol.
const UNIVERSAL: &[&str] = &[
    "server_port",
    "listen_ip",
    "listenIP",
    "network",
    "network_settings",
    "networkSettings",
    "tls",
    "tls_settings",
    "reality_settings",
    "server_name",
    "host",
    "cert_config",
    "auto_tls",
    "domain",
    "multiplex",
    "accept_proxy_protocol",
    "routes",
    "kernel_type",
    "kernel_log_level",
    "custom_outbounds",
    "custom_routes",
    "custom_route_rules",
];

/// Keys that only make sense for some protocols. Anything not listed here or
/// in `UNIVERSAL` is rejected, because the strict 7Node decoder would reject
/// it on the node after the panel had already answered 200.
const RESTRICTED: &[(&str, &[&str])] = &[
    ("cipher", &["shadowsocks", "vmess"]),
    ("plugin", &["shadowsocks"]),
    ("plugin_opts", &["shadowsocks"]),
    ("server_key", &["shadowsocks"]),
    ("flow", &["vless"]),
    ("decryption", &["vless"]),
    ("padding_scheme", &["anytls"]),
    ("up_mbps", &["hysteria"]),
    ("down_mbps", &["hysteria"]),
    ("bandwidth", &["hysteria"]),
    ("obfs", &["hysteria"]),
    ("obfs_password", &["hysteria"]),
    ("obfs-password", &["hysteria"]),
    ("version", &["hysteria", "tuic"]),
    ("congestion_control", &["hysteria", "tuic"]),
    ("transport", &["mieru"]),
    ("traffic_pattern", &["mieru"]),
];

pub fn find(kind: &str) -> Option<&'static Protocol> {
    PROTOCOLS.iter().find(|protocol| protocol.kind == kind)
}

fn restricted(key: &str) -> Option<&'static [&'static str]> {
    RESTRICTED
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, kinds)| *kinds)
}

fn as_int(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn bandwidth_int(value: &Value) -> Option<i64> {
    match value {
        Value::Null => Some(0),
        Value::String(text) if text.trim().is_empty() => Some(0),
        other => as_int(other),
    }
}

fn normalize_bandwidth_value(
    value: &Value,
    field: impl Into<String>,
) -> Result<Value, PolicyError> {
    let field = field.into();
    let Some(number) = bandwidth_int(value) else {
        return Err(fail("protocol_policy_invalid_value", field));
    };
    if !(0..=MAX_HYSTERIA_MBPS).contains(&number) {
        return Err(fail("protocol_policy_invalid_value", field));
    }
    Ok(json!(number))
}

/// Canonicalize the optional Hysteria bandwidth fields before persistence.
///
/// The admin form sends an empty string for an untouched numeric input. Keep
/// that UX, but never persist a string that the strict 7Node decoder would
/// reject: empty/null become numeric zero and numeric strings become numbers.
pub fn normalize_hysteria_bandwidth(policy: &mut Value) -> Result<(), PolicyError> {
    let Some(object) = policy.as_object_mut() else {
        return Err(fail("protocol_policy_not_object", ""));
    };
    for key in ["up_mbps", "down_mbps"] {
        if let Some(value) = object.get(key).cloned() {
            object.insert(key.to_owned(), normalize_bandwidth_value(&value, key)?);
        }
    }
    if let Some(value) = object.get_mut("bandwidth") {
        match value {
            Value::Null => *value = json!({}),
            Value::String(text) if text.trim().is_empty() => *value = json!({}),
            Value::Object(settings) => {
                for key in ["up", "down", "up_mbps", "down_mbps"] {
                    if let Some(raw) = settings.get(key).cloned() {
                        settings.insert(
                            key.to_owned(),
                            normalize_bandwidth_value(&raw, format!("bandwidth.{key}"))?,
                        );
                    }
                }
            }
            _ => {
                return Err(fail("protocol_policy_invalid_value", "bandwidth"));
            }
        }
    }
    Ok(())
}

/// Normalize a Mieru `transport` the way xbord-node-v3 does: default TCP,
/// uppercase. Returns the value to store.
pub fn normalize_mieru_transport(policy: &mut Value) {
    if let Some(protocol) = policy.as_object_mut().and_then(|o| o.get_mut("transport")) {
        let text = protocol
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("TCP")
            .to_ascii_uppercase();
        *protocol = json!(text);
    }
}

/// Name the 7Node runtime uses for this panel kind. XBoard keeps both
/// Hysteria generations under `hysteria`; only an explicit `version: 2`
/// selects the v2 runtime.
pub fn runtime_protocol(kind: &str, policy: &Value) -> &'static str {
    match find(kind) {
        Some(protocol)
            if protocol.kind == "hysteria" && policy.get("version").and_then(as_int) == Some(2) =>
        {
            "hysteria2"
        }
        Some(protocol) => protocol.kind,
        None => "",
    }
}

pub fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "token",
        "private_key",
        "privatekey",
        "secret",
    ]
    .iter()
    .any(|part| lower.contains(part))
        || matches!(lower.as_str(), "server_key" | "decryption")
}

/// A key holds a secret value unless it is a `*_ref` pointer to the secret store.
fn holds_secret(key: &str) -> bool {
    !key.to_ascii_lowercase().ends_with("_ref") && is_secret_key(key)
}

/// VLESS `decryption` defaults to the literal `none`, which is not a secret.
fn is_public_default(key: &str, value: &Value) -> bool {
    key.eq_ignore_ascii_case("decryption")
        && value
            .as_str()
            .is_some_and(|text| text.eq_ignore_ascii_case("none"))
}

pub fn looks_like_private_key(text: &str) -> bool {
    text.contains("-----BEGIN") && text.contains("PRIVATE KEY")
}

/// Whether a value looks like an inline certificate/key blob that a
/// browser-facing response must never expose.
pub fn masks_blob(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        looks_like_private_key(text) || text.contains("-----BEGIN CERTIFICATE-----")
    })
}

/// Whether a browser/API response must mask this entry.
pub fn masks_value(key: &str, value: &Value) -> bool {
    holds_secret(key) && !is_public_default(key, value)
}

#[derive(Debug, PartialEq, Eq)]
pub struct PolicyError {
    pub code: &'static str,
    pub field: String,
}

fn fail(code: &'static str, field: impl Into<String>) -> PolicyError {
    PolicyError {
        code,
        field: field.into(),
    }
}

/// Validate a node's `protocol_policy` against the registry.
///
/// The canonical panel model stores only secret references. The compatibility
/// adapter may resolve those references into inline values when constructing
/// the legacy XBoard wire payload, but inline secrets must never be accepted
/// into the panel's persisted policy. A `*_ref` form is accepted and passed
/// through unchanged.
pub fn validate_policy(kind: &str, policy: &Value) -> Result<(), PolicyError> {
    let protocol = find(kind).ok_or_else(|| fail("invalid_node_kind", ""))?;
    let object = policy
        .as_object()
        .ok_or_else(|| fail("protocol_policy_not_object", ""))?;

    for (key, value) in object {
        let lookup = key.strip_suffix("_ref").unwrap_or(key);
        match restricted(lookup) {
            Some(kinds) if !kinds.contains(&protocol.kind) => {
                return Err(fail("protocol_policy_field_not_applicable", key.as_str()));
            }
            Some(_) => {}
            None if UNIVERSAL.contains(&lookup) => {}
            None => return Err(fail("protocol_policy_unknown_field", key.as_str())),
        }
        check_value(protocol, key, value)?;
    }
    validate_inline_secrets(policy)?;
    Ok(())
}

/// Reject inline credentials and key material anywhere in a policy tree.
///
/// The policy is intentionally recursive because protocol-specific settings,
/// certificate settings, routes and custom outbounds are all JSON objects. A
/// field ending in `_ref` is a pointer into the node-local secret store and is
/// therefore allowed; its value is not traversed as configuration data.
fn validate_inline_secrets(policy: &Value) -> Result<(), PolicyError> {
    fn walk(value: &Value, path: &str) -> Result<(), PolicyError> {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    let child_path = if path.is_empty() {
                        key.to_owned()
                    } else {
                        format!("{path}.{key}")
                    };
                    if key.to_ascii_lowercase().ends_with("_ref") {
                        if !child
                            .as_str()
                            .is_some_and(|reference| !reference.trim().is_empty())
                        {
                            return Err(fail("protocol_policy_invalid_value", child_path));
                        }
                        continue;
                    }
                    if holds_secret(key) && !is_public_default(key, child) {
                        return Err(fail("protocol_policy_inline_secret", child_path));
                    }
                    walk(child, &child_path)?;
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    let child_path = format!("{path}[{index}]");
                    walk(child, &child_path)?;
                }
            }
            Value::String(text)
                if looks_like_private_key(text) || text.contains("-----BEGIN CERTIFICATE-----") =>
            {
                return Err(fail("protocol_policy_inline_secret", path));
            }
            _ => {}
        }
        Ok(())
    }

    walk(policy, "")
}

fn check_value(protocol: &Protocol, key: &str, value: &Value) -> Result<(), PolicyError> {
    let invalid = || fail("protocol_policy_invalid_value", key);
    match key {
        "server_port" => {
            let port = as_int(value).ok_or_else(invalid)?;
            if !(1..=65_535).contains(&port) {
                return Err(invalid());
            }
        }
        "network" => {
            if let Some(allowed) = protocol.networks {
                let text = value.as_str().ok_or_else(invalid)?;
                if !allowed.contains(&text) {
                    return Err(invalid());
                }
            }
        }
        "tls" => match value {
            Value::Object(_) => {}
            other => {
                if !matches!(as_int(other), Some(0..=2)) {
                    return Err(invalid());
                }
            }
        },
        "version" => {
            let number = as_int(value).ok_or_else(invalid)?;
            let allowed: &[i64] = if protocol.kind == "tuic" {
                &[0, 5]
            } else {
                &[0, 1, 2]
            };
            if !allowed.contains(&number) {
                return Err(invalid());
            }
        }
        "up_mbps" | "down_mbps" => {
            if !matches!(bandwidth_int(value), Some(0..=MAX_HYSTERIA_MBPS)) {
                return Err(invalid());
            }
        }
        "bandwidth" => {
            let Some(object) = value.as_object() else {
                if matches!(value, Value::Null)
                    || value.as_str().is_some_and(|text| text.trim().is_empty())
                {
                    return Ok(());
                }
                return Err(invalid());
            };
            for (name, child) in object {
                match name.as_str() {
                    "up" | "down" | "up_mbps" | "down_mbps"
                        if matches!(bandwidth_int(child), Some(0..=MAX_HYSTERIA_MBPS)) => {}
                    "disable_loss_compensation" | "disableLossCompensation"
                        if child.is_boolean() => {}
                    _ => {
                        return Err(fail(
                            "protocol_policy_invalid_value",
                            format!("bandwidth.{name}"),
                        ));
                    }
                }
            }
        }
        "congestion_control" => {
            let value = value.as_str().map(str::trim).map(str::to_ascii_lowercase);
            if !matches!(
                value.as_deref(),
                Some("cubic" | "new_reno" | "reno" | "bbr" | "brutal")
            ) {
                return Err(invalid());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Catalog served to the admin UI and to operators.
pub fn catalog() -> Value {
    let items: Vec<Value> = PROTOCOLS
        .iter()
        .map(|protocol| {
            let mut fields: Vec<&str> = UNIVERSAL.to_vec();
            fields.extend(
                RESTRICTED
                    .iter()
                    .filter(|(_, kinds)| kinds.contains(&protocol.kind))
                    .map(|(name, _)| *name),
            );
            let runtime = if protocol.kind == "hysteria" {
                json!({ "1": "hysteria", "2": "hysteria2" })
            } else {
                json!(protocol.kind)
            };
            json!({
                "kind": protocol.kind,
                "label": protocol.label,
                "networks": protocol.networks,
                "fields": fields,
                "runtime_protocol": runtime,
                "runtimes": {
                    "go": protocol.go,
                    "xray": protocol.xray,
                    "rust": protocol.rust,
                },
            })
        })
        .collect();
    json!({
        "spec_version": SPEC_VERSION,
        "items": items,
        "dns_providers": DNS_PROVIDERS,
        "singbox_networks": SINGBOX_NETWORKS,
        "xray_networks": XRAY_NETWORKS,
        "secret_policy": "Nodes receive inline secrets on the wire like XBoard; browser-facing responses redact every secret key and PEM blob.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds() -> Vec<&'static str> {
        PROTOCOLS.iter().map(|protocol| protocol.kind).collect()
    }

    #[test]
    fn registry_matches_the_xboard_dropdown() {
        assert_eq!(
            kinds(),
            [
                "shadowsocks",
                "vmess",
                "trojan",
                "hysteria",
                "vless",
                "tuic",
                "socks",
                "naive",
                "http",
                "mieru",
                "anytls"
            ]
        );
    }

    #[test]
    fn every_panel_protocol_has_a_rust_runtime() {
        let missing: Vec<_> = PROTOCOLS
            .iter()
            .filter(|p| !p.rust)
            .map(|p| p.kind)
            .collect();
        assert!(missing.is_empty(), "still missing in Rust: {missing:?}");
        assert!(PROTOCOLS.iter().all(|p| p.go));
    }

    #[test]
    fn hysteria_version_selects_runtime_name() {
        assert_eq!(
            runtime_protocol("hysteria", &json!({"version": 2})),
            "hysteria2"
        );
        assert_eq!(
            runtime_protocol("hysteria", &json!({"version": "2"})),
            "hysteria2"
        );
        assert_eq!(
            runtime_protocol("hysteria", &json!({"version": 1})),
            "hysteria"
        );
        assert_eq!(runtime_protocol("hysteria", &json!({})), "hysteria");
        assert_eq!(runtime_protocol("vless", &json!({"version": 2})), "vless");
        assert_eq!(runtime_protocol("nope", &json!({})), "");
    }

    #[test]
    fn accepts_a_realistic_vless_reality_policy() {
        let policy = json!({
            "network": "grpc",
            "tls": 2,
            "tls_settings": {"server_name": "example.com", "private_key_ref": "vault://n1/reality"},
            "flow": "xtls-rprx-vision",
            "decryption": "none",
        });
        assert_eq!(validate_policy("vless", &policy), Ok(()));
    }

    #[test]
    fn rejects_unknown_and_inapplicable_fields() {
        let err = validate_policy("vless", &json!({"colour": 1})).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("protocol_policy_unknown_field", "colour")
        );
        let err = validate_policy("trojan", &json!({"flow": "x"})).unwrap_err();
        assert_eq!(err.code, "protocol_policy_field_not_applicable");
        let err = validate_policy("shadowsocks", &json!({"up_mbps": 10})).unwrap_err();
        assert_eq!(err.code, "protocol_policy_field_not_applicable");
        assert_eq!(
            validate_policy("bogus", &json!({})).unwrap_err().code,
            "invalid_node_kind"
        );
        assert_eq!(
            validate_policy("vless", &json!([])).unwrap_err().code,
            "protocol_policy_not_object"
        );
    }

    #[test]
    fn rejects_inline_secrets_but_allows_references() {
        let err = validate_policy("shadowsocks", &json!({"server_key": "abc"})).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("protocol_policy_inline_secret", "server_key")
        );
        assert_eq!(
            validate_policy("shadowsocks", &json!({"server_key_ref": "vault://x"})),
            Ok(())
        );
        assert_eq!(
            validate_policy("shadowsocks", &json!({"server_key_ref": ""}))
                .unwrap_err()
                .code,
            "protocol_policy_invalid_value"
        );
        let err =
            validate_policy("vless", &json!({"tls_settings": {"private_key": "k"}})).unwrap_err();
        assert_eq!(err.field, "tls_settings.private_key");
        let err = validate_policy(
            "trojan",
            &json!({"custom_outbounds": [{"settings": {"password": "p"}}]}),
        )
        .unwrap_err();
        assert_eq!(err.field, "custom_outbounds[0].settings.password");
        let pem = "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----";
        let err = validate_policy("trojan", &json!({"cert_config": {"key": pem}})).unwrap_err();
        assert_eq!(err.code, "protocol_policy_inline_secret");
        assert_eq!(
            validate_policy("vless", &json!({"decryption": "none"})),
            Ok(())
        );
        assert_eq!(
            validate_policy(
                "vless",
                &json!({"decryption": "mlkem768x25519plus.native.0rtt.KEY"})
            )
            .unwrap_err()
            .code,
            "protocol_policy_inline_secret"
        );
    }

    #[test]
    fn rejects_out_of_range_values() {
        for (kind, policy) in [
            ("vless", json!({"network": "carrier-pigeon"})),
            ("vless", json!({"tls": 3})),
            ("tuic", json!({"version": 4})),
            ("hysteria", json!({"version": 3})),
            ("hysteria", json!({"up_mbps": -1})),
        ] {
            assert_eq!(
                validate_policy(kind, &policy).unwrap_err().code,
                "protocol_policy_invalid_value",
                "{kind} {policy}"
            );
        }
        assert_eq!(
            validate_policy("hysteria", &json!({"version": 2, "up_mbps": 100})),
            Ok(())
        );
        assert_eq!(validate_policy("tuic", &json!({"version": 5})), Ok(()));
    }

    #[test]
    fn hysteria_bandwidth_empty_and_zero_are_unlimited() {
        for policy in [
            json!({"up_mbps": null, "down_mbps": ""}),
            json!({"bandwidth": {"up": null, "down": ""}}),
        ] {
            assert_eq!(validate_policy("hysteria", &policy), Ok(()));
            let mut normalized = policy;
            normalize_hysteria_bandwidth(&mut normalized).unwrap();
            assert_eq!(normalized["up_mbps"].as_i64().unwrap_or(0), 0);
            if normalized.get("bandwidth").is_some() {
                assert_eq!(normalized["bandwidth"]["up"], json!(0));
                assert_eq!(normalized["bandwidth"]["down"], json!(0));
            }
        }
        let mut numeric = json!({"up_mbps": "100", "down_mbps": 200});
        normalize_hysteria_bandwidth(&mut numeric).unwrap();
        assert_eq!(numeric["up_mbps"], json!(100));
        assert_eq!(numeric["down_mbps"], json!(200));
    }

    #[test]
    fn hysteria_bandwidth_and_congestion_are_bounded() {
        for policy in [
            json!({"up_mbps": 1_000_001}),
            json!({"down_mbps": -1}),
            json!({"bandwidth": {"up": "not-a-number"}}),
            json!({"bandwidth": {"unexpected": 1}}),
            json!({"congestion_control": "unknown"}),
        ] {
            assert_eq!(
                validate_policy("hysteria", &policy).unwrap_err().code,
                "protocol_policy_invalid_value"
            );
        }
        assert_eq!(
            validate_policy(
                "hysteria",
                &json!({"version": 2, "up_mbps": 100, "down_mbps": 200, "congestion_control": "brutal"})
            ),
            Ok(())
        );
    }

    #[test]
    fn masking_covers_keys_the_old_list_missed() {
        assert!(masks_value("server_key", &json!("x")));
        assert!(masks_value("decryption", &json!("mlkem768x25519plus.KEY")));
        assert!(!masks_value("decryption", &json!("none")));
        assert!(masks_value("obfs-password", &json!("x")));
        assert!(!masks_value("server_key_ref", &json!("vault://x")));
        assert!(!masks_value("server_name", &json!("example.com")));
    }

    #[test]
    fn catalog_lists_only_applicable_fields() {
        let catalog = catalog();
        let items = catalog["items"].as_array().unwrap();
        assert_eq!(items.len(), 11);
        let vless = items.iter().find(|i| i["kind"] == "vless").unwrap();
        let fields: Vec<_> = vless["fields"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(fields.contains(&"flow") && !fields.contains(&"cipher"));
        let mieru = items.iter().find(|i| i["kind"] == "mieru").unwrap();
        assert_eq!(mieru["runtimes"]["rust"], true);
    }
}
