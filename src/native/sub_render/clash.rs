//! Clash Meta / Premium / Stash（YAML），照搬Pandora `render/clash.go`、`clash_meta.go`、`clash_meta_fakeip.go`、`stash.go`。
//!
//! 节点写成行内 YAML（自己拼，不引 YAML 库）：键按 name、type、server、port 在前，其余按键名排，
//! 同一份订阅每次拉取逐字相同。Pandora的伪装域名、ECH、自签证书指纹、端口跳跃 7Board 没有，不出。

use super::clash_rules::{RULES_AI, RULES_HEAD, RULES_STREAM, RULES_TAIL};
use super::stream::{
    Stream, anytls_fingerprint, cfg_bool, cfg_str, grpc_authority_mismatch,
    hysteria2_obfs_password, is_anytls_reality, mieru_transport, parse_stream, ss_method,
    tls_hints,
};
use super::{JsonMap, Node, SubFormat, fill_template};
use serde_json::{Value, json};
use std::fmt::Write as _;

const DEFAULT_CLASH_TEMPLATE: &str = "mixed-port: 7890\nallow-lan: false\nmode: rule\nlog-level: info\n\n{{proxies}}\n\nproxy-groups:\n{{proxy_groups}}\n\nrules:\n  - DOMAIN-SUFFIX,ac.luji.ai,节点选择\n  - GEOIP,CN,DIRECT\n  - MATCH,节点选择\n";

const DEFAULT_CLASH_META_TEMPLATE: &str = "mixed-port: 7890
allow-lan: false
mode: rule
log-level: info
ipv6: true
unified-delay: true
tcp-concurrent: true
profile:
  store-selected: true

sniffer:
  enable: true
  force-dns-mapping: true
  parse-pure-ip: false
  override-destination: true
  sniff:
    TLS: {ports: [443, 8443], override-destination: true}
    HTTP: {ports: [80, 8080-8880], override-destination: true}
    QUIC: {ports: [443]}
  skip-domain: ['Mijia Cloud', dlg.io.mi.com]

dns:
  enable: true
  ipv6: true
{{dns_core}}
{{dns_policy}}
{{proxies}}

proxy-groups:
{{proxy_groups}}

rules:
{{rules}}
";

const DEFAULT_NAMESERVER: &str =
    "[223.5.5.5, 119.29.29.29, 180.76.76.76, 182.254.118.118, 180.184.2.2]";
const DOMESTIC_DOH: &str =
    r#"["https://223.5.5.5/dns-query#DIRECT", "https://doh.pub/dns-query#DIRECT"]"#;
const FOREIGN_DOH: &str =
    r#"["https://1.1.1.1/dns-query#节点选择", "https://8.8.8.8/dns-query#节点选择"]"#;
const FAKE_IP_FILTER: &str = r#"["*.lan", "*.local", "time.*.com", "time.*.gov", "time.*.edu.cn", "ntp.*.com", "+.pool.ntp.org", "+.msftconnecttest.com", "+.msftncsi.com", "captive.apple.com", "connectivitycheck.gstatic.com", "connectivitycheck.android.com"]"#;
const PROBE_GSTATIC: &str = "url: 'https://www.gstatic.com/generate_204', expected-status: 204";

/// 模板 A（redir-host，缺省）的 dns 段。
fn dns_core_redir_host() -> String {
    format!(
        "  enhanced-mode: redir-host\n  use-hosts: true\n  use-system-hosts: false\n  cache-algorithm: arc\n  default-nameserver: {DEFAULT_NAMESERVER}\n  proxy-server-nameserver: {DOMESTIC_DOH}"
    )
}

/// 模板 B（fake-ip）的 dns 段：规则里的 DIRECT 域名后缀走国内 DoH，其余走境外 DoH。
pub(super) fn dns_core_fake_ip() -> String {
    let mut out = String::new();
    out.push_str("  enhanced-mode: fake-ip\n");
    out.push_str("  fake-ip-range: 198.18.0.1/16\n");
    let _ = writeln!(out, "  fake-ip-filter: {FAKE_IP_FILTER}");
    out.push_str("  use-hosts: true\n");
    out.push_str("  use-system-hosts: false\n");
    out.push_str("  cache-algorithm: arc\n");
    let _ = writeln!(out, "  default-nameserver: {DEFAULT_NAMESERVER}");
    let _ = writeln!(out, "  nameserver: {FOREIGN_DOH}");
    out.push_str("  nameserver-policy:\n");
    for suffix in direct_suffixes() {
        let _ = writeln!(out, "    \"+.{suffix}\": {DOMESTIC_DOH}");
    }
    let _ = write!(out, "  proxy-server-nameserver: {DOMESTIC_DOH}");
    out
}

fn direct_suffixes() -> Vec<&'static str> {
    RULES_TAIL
        .split('\n')
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("- ").unwrap_or(line).trim();
            let parts = line.split(',').collect::<Vec<_>>();
            (parts.len() == 3 && parts[0] == "DOMAIN-SUFFIX" && parts[2] == "DIRECT")
                .then_some(parts[1])
        })
        .collect()
}

fn meta_rules() -> String {
    format!("{RULES_HEAD}\n{RULES_AI}\n{RULES_STREAM}\n{RULES_TAIL}")
}

/// 渲染 Clash 系配置，返回 (Content-Type, 正文)。信息节点只进手动选择组；一个真实节点都写不出时信息节点也不写。
pub(super) fn render(nodes: &[Node], format: SubFormat, fake_ip: bool) -> (&'static str, String) {
    let convert = |node: &Node| match format {
        SubFormat::Stash => node_to_stash(node),
        SubFormat::ClashPremium => node_to_clash(node, true),
        _ => node_to_clash(node, false),
    };
    let mut real = Vec::new();
    let mut real_names = Vec::new();
    for node in nodes.iter().filter(|node| !node.info) {
        if let Some(proxy) = convert(node) {
            real.push(proxy);
            real_names.push(node.name.clone());
        }
    }
    let mut info = Vec::new();
    let mut info_names = Vec::new();
    if !real.is_empty() {
        for node in nodes.iter().filter(|node| node.info) {
            if let Some(proxy) = convert(node) {
                info.push(proxy);
                info_names.push(node.name.clone());
            }
        }
    }
    let mut proxies = String::new();
    if real.is_empty() {
        proxies.push_str("proxies: []");
    } else {
        proxies.push_str("proxies:");
        for proxy in info.iter().chain(&real) {
            proxies.push_str("\n  - ");
            write_inline(&mut proxies, proxy);
        }
    }
    if format == SubFormat::ClashMeta {
        let dns_core = if fake_ip {
            dns_core_fake_ip()
        } else {
            dns_core_redir_host()
        };
        let groups = meta_groups(&real_names, &info_names);
        let rules = meta_rules();
        let body = fill_template(
            DEFAULT_CLASH_META_TEMPLATE,
            &[
                ("{{dns_core}}", &dns_core),
                ("{{proxies}}", &proxies),
                ("{{proxy_groups}}", &groups),
                ("{{dns_policy}}", ""),
                ("{{rules}}", &rules),
            ],
        );
        return ("text/yaml; charset=utf-8", body);
    }
    let groups = if real.is_empty() {
        "  - {name: 节点选择, type: select, proxies: [DIRECT]}".to_owned()
    } else {
        let names = join_quoted(&real_names);
        let select = if info_names.is_empty() {
            names.clone()
        } else {
            format!("{}, {names}", join_quoted(&info_names))
        };
        format!(
            "  - {{name: 自动选择, type: url-test, url: 'http://www.gstatic.com/generate_204', interval: 300, proxies: [{names}]}}\n  - {{name: 节点选择, type: select, proxies: [自动选择, {select}]}}"
        )
    };
    let body = fill_template(
        DEFAULT_CLASH_TEMPLATE,
        &[("{{proxies}}", &proxies), ("{{proxy_groups}}", &groups)],
    );
    ("text/yaml; charset=utf-8", body)
}

/// Meta 的策略组：节点选择（手动）、自动选择、故障转移（都不含信息节点）、流媒体。
pub(super) fn meta_groups(real_names: &[String], info_names: &[String]) -> String {
    if real_names.is_empty() {
        return "  - {name: 节点选择, type: select, proxies: [DIRECT]}\n  - {name: 流媒体, type: select, proxies: [节点选择]}".to_owned();
    }
    let nodes = join_quoted(real_names);
    let select = if info_names.is_empty() {
        nodes.clone()
    } else {
        format!("{}, {nodes}", join_quoted(info_names))
    };
    format!(
        "  - {{name: 节点选择, type: select, proxies: [自动选择, 故障转移, {select}, DIRECT]}}\n  - {{name: 自动选择, type: url-test, {PROBE_GSTATIC}, interval: 600, tolerance: 300, lazy: true, timeout: 5000, proxies: [{nodes}]}}\n  - {{name: 故障转移, type: fallback, {PROBE_GSTATIC}, interval: 300, lazy: true, timeout: 5000, proxies: [{nodes}]}}\n  - {{name: 流媒体, type: select, proxies: [节点选择, {nodes}]}}"
    )
}

fn base(node: &Node) -> JsonMap {
    let mut proxy = JsonMap::new();
    proxy.insert("name".to_owned(), json!(node.name));
    proxy.insert("server".to_owned(), json!(node.host));
    proxy.insert("port".to_owned(), json!(node.port));
    proxy.insert("udp".to_owned(), json!(true));
    proxy
}

fn set(proxy: &mut JsonMap, key: &str, value: Value) {
    proxy.insert(key.to_owned(), value);
}

/// 一条 proxy；连不上或客户端不认的组合返回 None（整条跳过）。
pub(super) fn node_to_clash(node: &Node, premium: bool) -> Option<JsonMap> {
    if premium && !premium_supported(node) {
        return None;
    }
    let mut proxy = base(node);
    let cfg = &node.cfg;
    match node.kind.as_str() {
        "vless" | "vmess" | "trojan" => {
            let stream = parse_stream(node);
            if !stream_supported(node, &stream) {
                return None;
            }
            match node.kind.as_str() {
                "vless" => {
                    set(&mut proxy, "type", json!("vless"));
                    set(&mut proxy, "uuid", json!(node.uuid));
                }
                "vmess" => {
                    set(&mut proxy, "type", json!("vmess"));
                    set(&mut proxy, "uuid", json!(node.uuid));
                    set(&mut proxy, "alterId", json!(0));
                    set(&mut proxy, "cipher", json!("auto"));
                }
                _ => {
                    set(&mut proxy, "type", json!("trojan"));
                    set(&mut proxy, "password", json!(node.password));
                }
            }
            set_stream(&mut proxy, node, &stream, premium);
        }
        "shadowsocks" => {
            let method = ss_method(cfg);
            if method.starts_with("2022-") {
                return None;
            }
            set(&mut proxy, "type", json!("ss"));
            set(&mut proxy, "password", json!(node.password));
            set(&mut proxy, "cipher", json!(method));
        }
        "hysteria2" => {
            set(&mut proxy, "type", json!("hysteria2"));
            set(&mut proxy, "password", json!(node.password));
            set_tls_hints(&mut proxy, cfg);
            let obfs = hysteria2_obfs_password(cfg);
            if !obfs.is_empty() {
                set(&mut proxy, "obfs", json!("salamander"));
                set(&mut proxy, "obfs-password", json!(obfs));
            }
        }
        "tuic" => {
            set(&mut proxy, "type", json!("tuic"));
            set(&mut proxy, "uuid", json!(node.uuid));
            set(&mut proxy, "password", json!(node.password));
            set(&mut proxy, "alpn", json!(["h3"]));
            set(
                &mut proxy,
                "congestion-controller",
                json!(cfg_str(cfg, "congestion_control", "bbr")),
            );
            set_tls_hints(&mut proxy, cfg);
        }
        "anytls" => {
            // mihomo 的 anytls 出站不认 reality-opts（Pandora实测握手失败）。
            if is_anytls_reality(cfg) {
                return None;
            }
            set(&mut proxy, "type", json!("anytls"));
            set(&mut proxy, "password", json!(node.password));
            set_tls_hints(&mut proxy, cfg);
            set(
                &mut proxy,
                "client-fingerprint",
                json!(anytls_fingerprint(cfg)),
            );
        }
        "mieru" => {
            set(&mut proxy, "type", json!("mieru"));
            set(&mut proxy, "username", json!(node.uuid));
            set(&mut proxy, "password", json!(node.password));
            set(&mut proxy, "transport", json!(mieru_transport(cfg)));
        }
        "socks" => {
            set(&mut proxy, "type", json!("socks5"));
            set(&mut proxy, "username", json!(node.uuid));
            set(&mut proxy, "password", json!(node.password));
            set(
                &mut proxy,
                "udp",
                json!(cfg_str(cfg, "network", "").eq_ignore_ascii_case("udp")),
            );
            if cfg_bool(cfg, "tls") {
                set(&mut proxy, "tls", json!(true));
            }
        }
        "http" => {
            set(&mut proxy, "type", json!("http"));
            set(&mut proxy, "username", json!(node.uuid));
            set(&mut proxy, "password", json!(node.password));
            proxy.remove("udp");
            if cfg_bool(cfg, "tls") {
                set(&mut proxy, "tls", json!(true));
            }
        }
        _ => return None,
    }
    Some(proxy)
}

/// Premium 内核只认 ss（非 2022）、socks、http、vmess/trojan（tcp、ws、grpc，h2 只给 vmess，无 REALITY）。
fn premium_supported(node: &Node) -> bool {
    match node.kind.as_str() {
        "shadowsocks" => !ss_method(&node.cfg).starts_with("2022-"),
        "socks" | "http" => true,
        "vmess" | "trojan" => {
            let stream = parse_stream(node);
            if stream.reality {
                return false;
            }
            match stream.network.as_str() {
                "tcp" | "ws" | "grpc" => true,
                "h2" => node.kind == "vmess",
                _ => false,
            }
        }
        _ => false,
    }
}

/// mihomo 表达不了的传输组合。
fn stream_supported(node: &Node, stream: &Stream) -> bool {
    if !stream.unsupported.is_empty() {
        return false;
    }
    match stream.network.as_str() {
        "mkcp" => false,
        "xhttp" => node.kind == "vless",
        "h2" => node.kind != "trojan",
        "grpc" => !grpc_authority_mismatch(node, stream),
        _ => true,
    }
}

fn set_sni(proxy: &mut JsonMap, kind: &str, sni: &str) {
    if sni.is_empty() {
        return;
    }
    let key = if kind == "trojan" {
        "sni"
    } else {
        "servername"
    };
    set(proxy, key, json!(sni));
}

fn set_stream(proxy: &mut JsonMap, node: &Node, stream: &Stream, premium: bool) {
    if stream.reality {
        let mut reality = JsonMap::new();
        reality.insert("public-key".to_owned(), json!(stream.public_key));
        if !stream.short_id.is_empty() {
            reality.insert("short-id".to_owned(), json!(stream.short_id));
        }
        set(proxy, "reality-opts", Value::Object(reality));
        set(proxy, "client-fingerprint", json!(stream.fingerprint));
        if node.kind != "trojan" {
            set(proxy, "tls", json!(true));
        }
        set_sni(proxy, &node.kind, &stream.sni);
    } else if stream.tls {
        if node.kind != "trojan" {
            set(proxy, "tls", json!(true));
        }
        set_sni(proxy, &node.kind, &stream.sni);
        if stream.insecure {
            set(proxy, "skip-cert-verify", json!(true));
        }
        if !stream.fingerprint.is_empty() && !premium {
            set(proxy, "client-fingerprint", json!(stream.fingerprint));
        }
    }
    if !stream.flow.is_empty() && node.kind == "vless" {
        set(proxy, "flow", json!(stream.flow));
    }
    match stream.network.as_str() {
        "ws" => {
            set(proxy, "network", json!("ws"));
            set(
                proxy,
                "ws-opts",
                json!({"path": stream.path, "headers": {"Host": stream.host}}),
            );
        }
        "httpupgrade" => {
            set(proxy, "network", json!("ws"));
            set(
                proxy,
                "ws-opts",
                json!({"path": stream.path, "headers": {"Host": stream.host}, "v2ray-http-upgrade": true}),
            );
        }
        "grpc" => {
            set(proxy, "network", json!("grpc"));
            set(
                proxy,
                "grpc-opts",
                json!({"grpc-service-name": stream.service_name}),
            );
        }
        "h2" => {
            set(proxy, "network", json!("h2"));
            set(
                proxy,
                "h2-opts",
                json!({"host": [stream.host], "path": stream.path}),
            );
        }
        "xhttp" => {
            set(proxy, "network", json!("xhttp"));
            set(
                proxy,
                "xhttp-opts",
                json!({"path": stream.path, "host": stream.host, "mode": stream.mode}),
            );
        }
        _ => set(proxy, "network", json!("tcp")),
    }
}

/// hysteria2 / tuic / anytls 的 SNI 叫 sni。
fn set_tls_hints(proxy: &mut JsonMap, cfg: &JsonMap) {
    let hints = tls_hints(cfg);
    if !hints.sni.is_empty() {
        set(proxy, "sni", json!(hints.sni));
    }
    if hints.insecure {
        set(proxy, "skip-cert-verify", json!(true));
    }
}

/// Stash：在 Meta 形状上按 Stash 文档改。
fn node_to_stash(node: &Node) -> Option<JsonMap> {
    if node.kind == "naive" {
        return None;
    }
    if node.kind == "shadowsocks" && ss_method(&node.cfg).starts_with("2022-") {
        return None;
    }
    if matches!(node.kind.as_str(), "vless" | "vmess" | "trojan") {
        let stream = parse_stream(node);
        if stream.network == "httpupgrade" || stream.network == "h2" {
            return None;
        }
    }
    let mut proxy = node_to_clash(node, false)?;
    match node.kind.as_str() {
        "hysteria2" => {
            if let Some(password) = proxy.remove("password") {
                proxy.insert("auth".to_owned(), password);
            }
        }
        "tuic" => set(&mut proxy, "version", json!(5)),
        "vless" | "vmess" => {
            if let Some(Value::String(sni)) = proxy.get("servername").cloned()
                && !sni.is_empty()
            {
                set(&mut proxy, "sni", json!(sni));
            }
        }
        _ => {}
    }
    Some(proxy)
}

fn key_rank(key: &str) -> u8 {
    match key {
        "name" => 0,
        "type" => 1,
        "server" => 2,
        "port" => 3,
        _ => 10,
    }
}

fn plain_key(key: &str) -> bool {
    key.chars()
        .all(|ch| ch == '-' || ch == '_' || ch.is_ascii_alphanumeric())
}

/// 行内 YAML：`{name: "a", type: "ss", ...}`。
pub(super) fn write_inline(out: &mut String, map: &JsonMap) {
    let mut keys = map.keys().map(String::as_str).collect::<Vec<_>>();
    keys.sort_by(|a, b| key_rank(a).cmp(&key_rank(b)).then(a.cmp(b)));
    out.push('{');
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        if plain_key(key) {
            out.push_str(key);
        } else {
            out.push_str(&go_quote(key));
        }
        out.push_str(": ");
        write_value(out, &map[*key]);
    }
    out.push('}');
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::String(text) => out.push_str(&go_quote(text)),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                match item {
                    Value::String(text) => out.push_str(&go_quote(text)),
                    other => write_value(out, other),
                }
            }
            out.push(']');
        }
        Value::Object(map) => write_inline(out, map),
        Value::Null => out.push_str("\"\""),
    }
}

/// Go `strconv.Quote` 的写法：双引号，转义 `"`、`\` 与控制字符，可打印的 Unicode 原样保留。
pub(super) fn go_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{07}' => out.push_str("\\a"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0b}' => out.push_str("\\v"),
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", ch as u32);
            }
            ch if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}' | '\u{feff}') => {
                if (ch as u32) <= 0xffff {
                    let _ = write!(out, "\\u{:04x}", ch as u32);
                } else {
                    let _ = write!(out, "\\U{:08x}", ch as u32);
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// 名字逐个加引号、用 ", " 连起来（策略组的 proxies 列表）。
pub(super) fn join_quoted(items: &[String]) -> String {
    items
        .iter()
        .map(|item| go_quote(item))
        .collect::<Vec<_>>()
        .join(", ")
}
