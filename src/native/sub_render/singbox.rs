//! sing-box（JSON），照搬Pandora `render/singbox.go` 与 `singbox_template.go`。
//!
//! 官方客户端把订阅当整份配置跑，所以带 TUN 入站、DNS 国内外分流与基础路由；规则集用 SagerNet 公开的
//! 远程 rule-set，经「自动选择」下载。sing-box 1.14 起用 `http_clients`，认不出版本给 `download_detour`。
//! Pandora的伪装域名、ECH、多路复用与端口跳跃 7Board 没有，不出。

use super::stream::{
    Stream, anytls_fingerprint, cfg_bool, cfg_str, grpc_authority_mismatch,
    hysteria2_obfs_password, is_anytls_reality, parse_stream, ss_method, tls_hints,
};
use super::{JsonMap, Node};
use serde_json::{Value, json};

const GEOSITE_PREFIX: &str = "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/";
const GEOIP_PREFIX: &str = "https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/";
const RULE_SET_HTTP_CLIENT: &str = "rule-set-download";

pub(super) fn render(nodes: &[Node], user_agent: &str) -> (&'static str, String) {
    let http_clients = core_version_at_least_1_14(user_agent);
    let mut outs = Vec::new();
    let mut tags = Vec::new();
    for node in nodes.iter().filter(|node| !node.info) {
        if let Some(out) = node_to_singbox(node) {
            outs.push(Value::Object(out));
            tags.push(node.name.clone());
        }
    }
    let mut info_outs = Vec::new();
    let mut info_tags = Vec::new();
    if !tags.is_empty() {
        for node in nodes.iter().filter(|node| node.info) {
            if let Some(out) = node_to_singbox(node) {
                info_outs.push(Value::Object(out));
                info_tags.push(node.name.clone());
            }
        }
    }
    let mut all = Vec::new();
    let (proxy, via) = if tags.is_empty() {
        ("direct", "")
    } else {
        let mut selector = vec!["自动选择".to_owned()];
        selector.extend(info_tags.iter().cloned());
        selector.extend(tags.iter().cloned());
        all.push(json!({"type": "selector", "tag": "节点选择", "outbounds": selector}));
        all.push(json!({
            "type": "urltest", "tag": "自动选择", "outbounds": tags,
            "url": "http://www.gstatic.com/generate_204", "interval": "5m"
        }));
        ("节点选择", "自动选择")
    };
    all.extend(info_outs);
    all.extend(outs);
    all.push(json!({"type": "direct", "tag": "direct"}));
    let frame = frame(all, proxy, via, http_clients);
    let body = serde_json::to_string_pretty(&frame).unwrap_or_else(|_| "{}".to_owned());
    ("application/json; charset=utf-8", body)
}

/// UA 里「sing-box」后紧跟的内核版本 ≥ 1.14。
pub(super) fn core_version_at_least_1_14(user_agent: &str) -> bool {
    let lower = user_agent.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(index) = rest.find("sing-box") {
        rest = &rest[index + "sing-box".len()..];
        let tail = rest.trim_start_matches([' ', '/', 'v']);
        let Some((major, after)) = leading_int(tail) else {
            continue;
        };
        let Some(after) = after.strip_prefix('.') else {
            continue;
        };
        let Some((minor, _)) = leading_int(after) else {
            continue;
        };
        return major > 1 || (major == 1 && minor >= 14);
    }
    false
}

fn leading_int(text: &str) -> Option<(u32, &str)> {
    let digits = text.bytes().take(4).take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    text[..digits]
        .parse()
        .ok()
        .map(|value| (value, &text[digits..]))
}

fn frame(outbounds: Vec<Value>, proxy: &str, via: &str, http_clients: bool) -> Value {
    let remote_rule_set = |tag: &str, prefix: &str| {
        let mut set = json!({"type": "remote", "tag": tag, "format": "binary", "url": format!("{prefix}{tag}.srs")});
        if !http_clients && !via.is_empty() {
            set["download_detour"] = json!(via);
        }
        set
    };
    let mut route_rules = vec![
        json!({"action": "sniff"}),
        json!({"protocol": "dns", "action": "hijack-dns"}),
        json!({"ip_is_private": true, "action": "route", "outbound": "direct"}),
    ];
    if proxy != "direct" {
        route_rules
            .push(json!({"domain_suffix": ["ac.luji.ai"], "action": "route", "outbound": proxy}));
    }
    route_rules.push(
        json!({"rule_set": ["geosite-cn", "geoip-cn"], "action": "route", "outbound": "direct"}),
    );
    let dns_rules =
        vec![json!({"rule_set": ["geosite-cn"], "action": "route", "server": "dns-direct"})];
    let rule_sets = vec![
        remote_rule_set("geosite-cn", GEOSITE_PREFIX),
        remote_rule_set("geoip-cn", GEOIP_PREFIX),
    ];
    let mut remote_dns = json!({"type": "https", "tag": "dns-remote", "server": "1.1.1.1"});
    if proxy != "direct" {
        remote_dns["detour"] = json!(proxy);
    }
    let mut route = json!({
        "rules": route_rules,
        "rule_set": rule_sets,
        "final": proxy,
        "auto_detect_interface": true,
        "default_domain_resolver": {"server": "dns-direct", "strategy": "prefer_ipv4"},
    });
    let mut frame = json!({
        "log": {"level": "warn"},
        "dns": {
            "servers": [remote_dns, {"type": "https", "tag": "dns-direct", "server": "223.5.5.5"}],
            "rules": dns_rules,
            "final": "dns-remote",
            "strategy": "ipv4_only",
        },
        "inbounds": [{
            "type": "tun", "tag": "tun-in",
            "address": ["172.19.0.1/30", "fdfe:dcba:9876::1/126"],
            "auto_route": true,
            "strict_route": true,
        }],
        "outbounds": outbounds,
        "experimental": {"cache_file": {"enabled": true}},
    });
    if http_clients {
        let mut client = json!({"tag": RULE_SET_HTTP_CLIENT});
        if !via.is_empty() {
            client["detour"] = json!(via);
        }
        frame["http_clients"] = json!([client]);
        route["default_http_client"] = json!(RULE_SET_HTTP_CLIENT);
    }
    frame["route"] = route;
    frame
}

fn set(out: &mut JsonMap, key: &str, value: Value) {
    out.insert(key.to_owned(), value);
}

/// 一个出站；sing-box 表达不了的组合返回 None。
pub(super) fn node_to_singbox(node: &Node) -> Option<JsonMap> {
    let cfg = &node.cfg;
    let mut out = JsonMap::new();
    set(&mut out, "tag", json!(node.name));
    set(&mut out, "server", json!(node.host));
    set(&mut out, "server_port", json!(node.port));
    match node.kind.as_str() {
        "vless" | "vmess" | "trojan" => {
            let stream = parse_stream(node);
            if !stream_supported(node, &stream) {
                return None;
            }
            match node.kind.as_str() {
                "vless" => {
                    set(&mut out, "type", json!("vless"));
                    set(&mut out, "uuid", json!(node.uuid));
                    if !stream.flow.is_empty() {
                        set(&mut out, "flow", json!(stream.flow));
                    }
                }
                "vmess" => {
                    set(&mut out, "type", json!("vmess"));
                    set(&mut out, "uuid", json!(node.uuid));
                    set(&mut out, "security", json!("auto"));
                }
                _ => {
                    set(&mut out, "type", json!("trojan"));
                    set(&mut out, "password", json!(node.password));
                }
            }
            if let Some(tls) = stream_tls(&stream) {
                set(&mut out, "tls", tls);
            }
            if let Some(transport) = transport(&stream) {
                set(&mut out, "transport", transport);
            }
        }
        "shadowsocks" => {
            let method = ss_method(cfg);
            if method.starts_with("2022-") {
                return None;
            }
            set(&mut out, "type", json!("shadowsocks"));
            set(&mut out, "method", json!(method));
            set(&mut out, "password", json!(node.password));
        }
        "hysteria2" => {
            set(&mut out, "type", json!("hysteria2"));
            set(&mut out, "password", json!(node.password));
            set(&mut out, "tls", Value::Object(plain_tls(cfg)));
            let obfs = hysteria2_obfs_password(cfg);
            if !obfs.is_empty() {
                set(
                    &mut out,
                    "obfs",
                    json!({"type": "salamander", "password": obfs}),
                );
            }
        }
        "tuic" => {
            set(&mut out, "type", json!("tuic"));
            set(&mut out, "uuid", json!(node.uuid));
            set(&mut out, "password", json!(node.password));
            set(
                &mut out,
                "congestion_control",
                json!(cfg_str(cfg, "congestion_control", "bbr")),
            );
            let mut tls = plain_tls(cfg);
            tls.insert("alpn".to_owned(), json!(["h3"]));
            set(&mut out, "tls", Value::Object(tls));
        }
        "anytls" => {
            set(&mut out, "type", json!("anytls"));
            set(&mut out, "password", json!(node.password));
            if is_anytls_reality(cfg) {
                if let Some(tls) = stream_tls(&parse_stream(node)) {
                    set(&mut out, "tls", tls);
                }
            } else {
                let mut tls = plain_tls(cfg);
                tls.insert(
                    "utls".to_owned(),
                    json!({"enabled": true, "fingerprint": anytls_fingerprint(cfg)}),
                );
                set(&mut out, "tls", Value::Object(tls));
            }
        }
        "naive" => {
            // Naive 客户端（Chromium 网络栈）不支持跳过证书校验。
            if tls_hints(cfg).insecure {
                return None;
            }
            set(&mut out, "type", json!("naive"));
            set(
                &mut out,
                "username",
                json!(cfg_str(cfg, "username", &node.uuid)),
            );
            set(&mut out, "password", json!(node.password));
            set(&mut out, "tls", Value::Object(plain_tls(cfg)));
        }
        "socks" => {
            if cfg_bool(cfg, "tls") {
                return None;
            }
            set(&mut out, "type", json!("socks"));
            set(&mut out, "version", json!("5"));
            set(&mut out, "username", json!(node.uuid));
            set(&mut out, "password", json!(node.password));
            if !cfg_str(cfg, "network", "").eq_ignore_ascii_case("udp") {
                set(&mut out, "network", json!("tcp"));
            }
        }
        "http" => {
            set(&mut out, "type", json!("http"));
            set(&mut out, "username", json!(node.uuid));
            set(&mut out, "password", json!(node.password));
            if cfg_bool(cfg, "tls") {
                set(&mut out, "tls", json!({"enabled": true}));
            }
        }
        _ => return None,
    }
    Some(out)
}

fn stream_supported(node: &Node, stream: &Stream) -> bool {
    if !stream.unsupported.is_empty() {
        return false;
    }
    match stream.network.as_str() {
        "mkcp" | "xhttp" => false,
        "grpc" => !grpc_authority_mismatch(node, stream),
        _ => true,
    }
}

fn tls_object(sni: &str, insecure: bool) -> JsonMap {
    let mut tls = JsonMap::new();
    tls.insert("enabled".to_owned(), json!(true));
    if !sni.is_empty() {
        tls.insert("server_name".to_owned(), json!(sni));
    }
    if insecure {
        tls.insert("insecure".to_owned(), json!(true));
    }
    tls
}

fn plain_tls(cfg: &JsonMap) -> JsonMap {
    let hints = tls_hints(cfg);
    tls_object(&hints.sni, hints.insecure)
}

fn stream_tls(stream: &Stream) -> Option<Value> {
    if stream.reality {
        let mut tls = tls_object(&stream.sni, false);
        let mut reality = JsonMap::new();
        reality.insert("enabled".to_owned(), json!(true));
        reality.insert("public_key".to_owned(), json!(stream.public_key));
        if !stream.short_id.is_empty() {
            reality.insert("short_id".to_owned(), json!(stream.short_id));
        }
        tls.insert("reality".to_owned(), Value::Object(reality));
        tls.insert(
            "utls".to_owned(),
            json!({"enabled": true, "fingerprint": stream.fingerprint}),
        );
        return Some(Value::Object(tls));
    }
    if stream.tls {
        let mut tls = tls_object(&stream.sni, stream.insecure);
        if !stream.fingerprint.is_empty() {
            tls.insert(
                "utls".to_owned(),
                json!({"enabled": true, "fingerprint": stream.fingerprint}),
            );
        }
        return Some(Value::Object(tls));
    }
    None
}

fn transport(stream: &Stream) -> Option<Value> {
    match stream.network.as_str() {
        "ws" => Some(json!({"type": "ws", "path": stream.path, "headers": {"Host": stream.host}})),
        "httpupgrade" => {
            Some(json!({"type": "httpupgrade", "path": stream.path, "host": stream.host}))
        }
        "grpc" => Some(json!({"type": "grpc", "service_name": stream.service_name})),
        "h2" => Some(
            json!({"type": "http", "host": [stream.host], "path": stream.path, "method": "PUT"}),
        ),
        _ => None,
    }
}
