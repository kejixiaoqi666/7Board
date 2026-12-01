//! 把 XBoard 形状的 `protocol_policy` 翻译成Pandora渲染用的内核字段名。
//!
//! 只认 7Board 节点表单实际会写的键；翻译不出能连的配置（hysteria v1、带插件或 2022 的 Shadowsocks、
//! 混淆缺密码）时整条节点不进新格式，旧 URI / base64 不受影响。

use super::{ClashNode, JsonMap, Node, subscription_string};
use serde_json::{Value, json};

fn object<'a>(map: &'a JsonMap, key: &str) -> Option<&'a JsonMap> {
    map.get(key).and_then(Value::as_object)
}

fn text(map: Option<&JsonMap>, keys: &[&str]) -> Option<String> {
    map.and_then(|map| subscription_string(map, keys))
}

fn truthy(map: Option<&JsonMap>, key: &str) -> Option<bool> {
    map.and_then(|map| map.get(key))
        .and_then(|value| match value {
            Value::Bool(value) => Some(*value),
            Value::Number(value) => value.as_f64().map(|number| number > 0.0),
            Value::String(value) => match value.trim() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        })
}

fn put(cfg: &mut JsonMap, key: &str, value: Option<String>) {
    if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
        cfg.insert(key.to_owned(), Value::String(value));
    }
}

pub(super) fn to_kernel(source: &ClashNode, index: usize) -> Option<Node> {
    if !(1..=65_535).contains(&source.port) || source.host.trim().is_empty() {
        return None;
    }
    let policy = source.policy.as_object().cloned().unwrap_or_default();
    let p = Some(&policy);
    let raw = source.kind.trim().to_ascii_lowercase();
    let kind = match raw.as_str() {
        "shadowsocks" | "ss" => "shadowsocks",
        "hysteria2" | "hy2" => "hysteria2",
        "hysteria" => {
            let version = text(p, &["version"]).unwrap_or_default();
            if version != "2" {
                return None;
            }
            "hysteria2"
        }
        "socks" | "socks5" => "socks",
        "naive" | "naiveproxy" => "naive",
        "vless" | "vmess" | "trojan" | "tuic" | "anytls" | "http" | "mieru" => raw.as_str(),
        _ => return None,
    };
    let tls_settings = object(&policy, "tls_settings");
    let reality_settings = object(&policy, "reality_settings");
    let tls_object = object(&policy, "tls");
    let top_sni = text(p, &["server_name", "sni"])
        .or_else(|| text(object(&policy, "cert_config"), &["domain"]));
    let tls_flag = match policy.get("tls") {
        Some(Value::Object(_)) | None => String::new(),
        Some(_) => text(p, &["tls"]).unwrap_or_default(),
    };
    let insecure = truthy(tls_settings, "allow_insecure")
        .or_else(|| truthy(tls_object, "allow_insecure"))
        .or_else(|| truthy(p, "allow_insecure"))
        .or_else(|| truthy(p, "insecure"))
        .unwrap_or(false);
    let mut cfg = JsonMap::new();
    let credential = source.credential.clone();
    let mut password = credential.clone();
    match kind {
        "vless" | "vmess" | "trojan" | "anytls" => {
            let reality =
                tls_flag == "2" || text(p, &["security"]).is_some_and(|value| value == "reality");
            let reality_source = reality_settings.or(tls_settings);
            if reality {
                cfg.insert("security".to_owned(), json!("reality"));
                put(
                    &mut cfg,
                    "public_key",
                    text(reality_source, &["public_key", "publicKey"]),
                );
                if let Some(short_id) = text(reality_source, &["short_id", "shortId", "sid"]) {
                    cfg.insert("short_ids".to_owned(), json!([short_id]));
                }
                let server_name = text(reality_settings, &["server_name", "sni", "dest"])
                    .or_else(|| text(tls_settings, &["server_name", "sni"]))
                    .or_else(|| top_sni.clone())
                    .map(|name| name.split(':').next().unwrap_or_default().to_owned());
                if let Some(server_name) = server_name.filter(|name| !name.is_empty()) {
                    cfg.insert("server_names".to_owned(), json!([server_name]));
                }
            } else {
                let tls = kind == "trojan"
                    || kind == "anytls"
                    || matches!(tls_flag.as_str(), "1" | "true");
                if tls {
                    cfg.insert("tls".to_owned(), Value::Bool(true));
                    put(
                        &mut cfg,
                        "server_name",
                        text(tls_settings, &["server_name", "sni"])
                            .or_else(|| text(tls_object, &["server_name", "sni"]))
                            .or_else(|| top_sni.clone()),
                    );
                    if insecure {
                        cfg.insert("allow_insecure".to_owned(), Value::Bool(true));
                    }
                }
            }
            let fingerprint = text(object(&policy, "utls"), &["fingerprint"])
                .or_else(|| text(tls_settings, &["fingerprint"]))
                .or_else(|| text(p, &["fingerprint"]));
            put(&mut cfg, "fingerprint", fingerprint);
            if kind == "vless" {
                put(&mut cfg, "flow", text(p, &["flow"]));
            }
            if kind == "anytls" {
                password = text(p, &["password", "uuid"]).unwrap_or(credential.clone());
            } else {
                stream_settings(&policy, &mut cfg);
            }
            if kind == "trojan" {
                password = text(p, &["password", "uuid"]).unwrap_or(credential.clone());
            }
        }
        "shadowsocks" => {
            let method = text(p, &["method", "cipher"])
                .unwrap_or_else(|| "chacha20-ietf-poly1305".to_owned());
            // 2022 多用户密钥与 obfs 插件 7Board 节点端未对口验证，新格式里不写近似配置。
            if method.starts_with("2022-")
                || text(p, &["plugin"]).is_some()
                || text(p, &["obfs"]).is_some_and(|value| value != "none")
            {
                return None;
            }
            cfg.insert("method".to_owned(), Value::String(method));
            password = text(p, &["password", "secret"]).unwrap_or(credential.clone());
        }
        "hysteria2" | "tuic" | "naive" => {
            put(
                &mut cfg,
                "server_name",
                text(tls_object, &["server_name", "sni"])
                    .or_else(|| text(tls_settings, &["server_name", "sni"]))
                    .or_else(|| top_sni.clone()),
            );
            if insecure {
                cfg.insert("allow_insecure".to_owned(), Value::Bool(true));
            }
            match kind {
                "hysteria2" => {
                    password = text(p, &["password", "auth", "uuid"]).unwrap_or(credential.clone());
                    if !hysteria2_obfs(&policy, &mut cfg) {
                        return None;
                    }
                }
                "tuic" => {
                    password = text(p, &["password", "uuid"]).unwrap_or(credential.clone());
                    put(
                        &mut cfg,
                        "congestion_control",
                        text(p, &["congestion_control"]),
                    );
                }
                _ => {
                    password = text(p, &["password"]).unwrap_or(credential.clone());
                    put(&mut cfg, "username", text(p, &["username", "user"]));
                }
            }
        }
        "socks" | "http" => {
            if tls_flag == "1" || tls_flag == "true" {
                cfg.insert("tls".to_owned(), Value::Bool(true));
                put(&mut cfg, "server_name", top_sni.clone());
                if insecure {
                    cfg.insert("allow_insecure".to_owned(), Value::Bool(true));
                }
            }
            put(&mut cfg, "network", text(p, &["network"]));
        }
        "mieru" => {
            put(&mut cfg, "transport", text(p, &["transport"]));
        }
        _ => return None,
    }
    let name = if source.name.trim().is_empty() {
        format!("{kind}-{}", source.port)
    } else {
        source.name.trim().to_owned()
    };
    Some(Node {
        name,
        kind: kind.to_owned(),
        host: source.host.trim().to_owned(),
        port: source.port,
        cfg,
        uuid: credential,
        password,
        source: Some(index),
        info: false,
    })
}

/// network 与 network_settings → 内核的 network / path / host / grpc_service_name / mode。
fn stream_settings(policy: &JsonMap, cfg: &mut JsonMap) {
    let p = Some(policy);
    let mut network = text(p, &["network", "transport"])
        .unwrap_or_else(|| "tcp".to_owned())
        .to_ascii_lowercase();
    if network == "http" {
        "h2".clone_into(&mut network);
    }
    let settings = object(policy, "network_settings").or_else(|| object(policy, "networkSettings"));
    let header_host = settings
        .and_then(|map| object(map, "headers"))
        .and_then(|headers| text(Some(headers), &["Host", "host"]));
    let host_value = settings
        .and_then(|map| map.get("host"))
        .and_then(|value| match value {
            Value::Array(values) => values.iter().find_map(Value::as_str).map(str::to_owned),
            Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
            _ => None,
        });
    match network.as_str() {
        "ws" | "httpupgrade" | "h2" | "xhttp" => {
            put(cfg, "path", text(settings, &["path"]));
            put(cfg, "host", header_host.or(host_value));
            if network == "xhttp" {
                put(cfg, "mode", text(settings, &["mode"]));
            }
        }
        "grpc" => {
            put(
                cfg,
                "grpc_service_name",
                text(settings, &["serviceName", "service_name"]),
            );
        }
        _ => {}
    }
    cfg.insert("network".to_owned(), Value::String(network));
}

/// hysteria2 混淆：对象形状 `{open, type, password}` 只在 open 为真时生效；旧字符串形状要配 obfs_password。
/// 开了混淆却没有密码返回 false（整条节点跳过）。
fn hysteria2_obfs(policy: &JsonMap, cfg: &mut JsonMap) -> bool {
    match policy.get("obfs") {
        Some(Value::Object(obfs)) => {
            let open = truthy(Some(obfs), "open").unwrap_or(false);
            if !open {
                return true;
            }
            match text(Some(obfs), &["password"]) {
                Some(password) => {
                    cfg.insert(
                        "obfs".to_owned(),
                        json!({"type": "salamander", "password": password}),
                    );
                    true
                }
                None => false,
            }
        }
        Some(Value::String(kind)) if !kind.trim().is_empty() && kind != "none" => {
            match text(Some(policy), &["obfs_password", "obfs-password"]) {
                Some(password) => {
                    cfg.insert(
                        "obfs".to_owned(),
                        json!({"type": "salamander", "password": password}),
                    );
                    true
                }
                None => false,
            }
        }
        _ => true,
    }
}
