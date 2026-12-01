//! 一行一个节点的格式：Surge、Surfboard（整份托管配置）、Loon、Quantumult X（只出节点行）。
//! 照搬Pandora `render/surge.go`、`surfboard.go`、`loon.go`、`quantumultx.go`；文档没有的写法整条跳过，不写近似配置。

use super::stream::{
    Stream, anytls_fingerprint, cfg_bool, cfg_str, hysteria2_obfs_password, is_anytls_reality,
    parse_stream, ss_method, tls_hints,
};
use super::{Node, drop_lines_with, fill_template, has_field_separator};

const SURFBOARD_TEMPLATE: &str = "#!MANAGED-CONFIG {{subscribe_url}} interval=43200 strict=false

[General]
loglevel = notify
dns-server = system, 223.5.5.5, 119.29.29.29
skip-proxy = 127.0.0.1, 192.168.0.0/16, 10.0.0.0/8, 172.16.0.0/12, 100.64.0.0/10, localhost, *.local
proxy-test-url = http://www.gstatic.com/generate_204
internet-test-url = http://www.gstatic.com/generate_204

[Proxy]
{{proxies}}

[Proxy Group]
{{proxy_groups}}

[Rule]
DOMAIN-SUFFIX,ac.luji.ai,节点选择
GEOIP,CN,DIRECT
FINAL,节点选择
";

const SURGE_TEMPLATE: &str = "#!MANAGED-CONFIG {{subscribe_url}} interval=43200 strict=false

[General]
loglevel = notify
dns-server = system, 223.5.5.5, 119.29.29.29
skip-proxy = 127.0.0.1, 192.168.0.0/16, 10.0.0.0/8, 172.16.0.0/12, 100.64.0.0/10, localhost, *.local
proxy-test-url = http://www.gstatic.com/generate_204
internet-test-url = http://www.gstatic.com/generate_204
test-timeout = 5

[Proxy]
{{proxies}}

[Proxy Group]
{{proxy_groups}}

[Rule]
DOMAIN-SUFFIX,ac.luji.ai,节点选择
GEOIP,CN,DIRECT
FINAL,节点选择
";

const TEXT: &str = "text/plain; charset=utf-8";

/// 字段里有换行的整行不要（一行一个节点，换行会把配置拆开）。
fn one_line(line: Option<String>) -> Option<String> {
    line.filter(|line| !line.contains(['\r', '\n']))
}

/// 真实节点在前算；有真实行时信息行放最前。返回 (行, 真实名字, 信息名字)。
fn collect(
    nodes: &[Node],
    line: impl Fn(&Node) -> Option<String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut real_lines = Vec::new();
    let mut real_names = Vec::new();
    for node in nodes.iter().filter(|node| !node.info) {
        if let Some(text) = one_line(line(node)) {
            real_lines.push(text);
            real_names.push(node.name.clone());
        }
    }
    let mut lines = Vec::new();
    let mut info_names = Vec::new();
    if !real_lines.is_empty() {
        for node in nodes.iter().filter(|node| node.info) {
            if let Some(text) = one_line(line(node)) {
                lines.push(text);
                info_names.push(node.name.clone());
            }
        }
    }
    lines.extend(real_lines);
    (lines, real_names, info_names)
}

fn managed_profile(
    nodes: &[Node],
    template: &str,
    subscribe_url: &str,
    line: impl Fn(&Node) -> Option<String>,
) -> (&'static str, String) {
    let (lines, real_names, info_names) = collect(nodes, line);
    let template = if subscribe_url.is_empty() {
        drop_lines_with(template, "{{subscribe_url}}")
    } else {
        template.to_owned()
    };
    let groups = if real_names.is_empty() {
        "节点选择 = select, DIRECT".to_owned()
    } else {
        let auto = format!(
            "自动选择 = url-test, {}, url=http://www.gstatic.com/generate_204, interval=600",
            real_names.join(", ")
        );
        let mut select = vec!["自动选择".to_owned()];
        select.extend(info_names);
        select.extend(real_names);
        format!("{auto}\n节点选择 = select, {}", select.join(", "))
    };
    let proxies = lines.join("\n");
    let body = fill_template(
        &template,
        &[
            ("{{proxies}}", &proxies),
            ("{{proxy_groups}}", &groups),
            ("{{subscribe_url}}", subscribe_url),
        ],
    );
    (TEXT, body)
}

pub(super) fn render_surfboard(nodes: &[Node], subscribe_url: &str) -> (&'static str, String) {
    managed_profile(nodes, SURFBOARD_TEMPLATE, subscribe_url, surfboard_line)
}

pub(super) fn render_surge(nodes: &[Node], subscribe_url: &str) -> (&'static str, String) {
    managed_profile(nodes, SURGE_TEMPLATE, subscribe_url, surge_line)
}

pub(super) fn render_loon(nodes: &[Node]) -> (&'static str, String) {
    let (lines, _, _) = collect(nodes, loon_line);
    (
        TEXT,
        fill_template("{{proxies}}\n", &[("{{proxies}}", &lines.join("\n"))]),
    )
}

pub(super) fn render_quantumult_x(nodes: &[Node]) -> (&'static str, String) {
    let (lines, _, _) = collect(nodes, quantumult_x_line);
    (TEXT, format!("{}\n", lines.join("\n")))
}

fn socks_udp(node: &Node) -> bool {
    cfg_str(&node.cfg, "network", "").eq_ignore_ascii_case("udp")
}

/// sni 与证书校验两个字段（Surge、Surfboard 共用写法）。
fn tls_parts(parts: &mut Vec<String>, sni: &str, insecure: bool) {
    if !sni.is_empty() {
        parts.push(format!("sni={sni}"));
    }
    if insecure {
        parts.push("skip-cert-verify=true".to_owned());
    }
}

fn head(node: &Node, proto: &str) -> Vec<String> {
    vec![
        format!("{} = {proto}", node.name),
        node.host.clone(),
        node.port.to_string(),
    ]
}

fn surfboard_line(node: &Node) -> Option<String> {
    let cfg = &node.cfg;
    match node.kind.as_str() {
        "shadowsocks" => {
            let method = ss_method(cfg);
            (!method.starts_with("2022-")).then(|| {
                format!(
                    "{} = ss, {}, {}, encrypt-method={method}, password={}, udp-relay=true",
                    node.name, node.host, node.port, node.password
                )
            })
        }
        "vmess" | "trojan" => {
            let stream = parse_stream(node);
            if !stream.unsupported.is_empty()
                || stream.reality
                || !matches!(stream.network.as_str(), "tcp" | "ws")
            {
                return None;
            }
            let vmess = node.kind == "vmess";
            let mut parts = head(node, &node.kind);
            parts.push(if vmess {
                format!("username={}", node.uuid)
            } else {
                format!("password={}", node.password)
            });
            ws_parts(&mut parts, &stream, false);
            if stream.tls {
                parts.push("tls=true".to_owned());
                tls_parts(&mut parts, &stream.sni, stream.insecure);
            }
            if vmess {
                parts.push("vmess-aead=true".to_owned());
            }
            parts.push("udp-relay=true".to_owned());
            Some(parts.join(", "))
        }
        "anytls" => {
            if is_anytls_reality(cfg) {
                return None;
            }
            let hints = tls_hints(cfg);
            let mut parts = head(node, "anytls");
            parts.push(node.password.clone());
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            Some(parts.join(", "))
        }
        "hysteria2" => {
            let hints = tls_hints(cfg);
            let mut parts = head(node, "hysteria2");
            parts.push(format!("password={}", node.password));
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            let obfs = hysteria2_obfs_password(cfg);
            if !obfs.is_empty() {
                parts.push(format!("salamander-password={obfs}"));
            }
            parts.push("udp-relay=true".to_owned());
            Some(parts.join(", "))
        }
        "tuic" => {
            let hints = tls_hints(cfg);
            let mut parts = head(node, "tuic-v5");
            parts.push(format!("uuid={}", node.uuid));
            parts.push(format!("password={}", node.password));
            parts.push("alpn=h3".to_owned());
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            parts.push("udp-relay=true".to_owned());
            Some(parts.join(", "))
        }
        "socks" => {
            let proto = if cfg_bool(cfg, "tls") {
                "socks5-tls"
            } else {
                "socks5"
            };
            Some(format!(
                "{} = {proto}, {}, {}, {}, {}, udp-relay={}",
                node.name,
                node.host,
                node.port,
                node.uuid,
                node.password,
                socks_udp(node)
            ))
        }
        "http" => {
            let proto = if cfg_bool(cfg, "tls") {
                "https"
            } else {
                "http"
            };
            Some(format!(
                "{} = {proto}, {}, {}, {}, {}",
                node.name, node.host, node.port, node.uuid, node.password
            ))
        }
        _ => None,
    }
}

/// ws（以及 Surge VLESS 的 httpupgrade）路径与 Host。
fn ws_parts(parts: &mut Vec<String>, stream: &Stream, http_upgrade: bool) {
    if stream.network == "ws" || (http_upgrade && stream.network == "httpupgrade") {
        parts.push("ws=true".to_owned());
        parts.push(format!("ws-path={}", stream.path));
        if stream.network == "httpupgrade" {
            parts.push("ws-http-upgrade=true".to_owned());
        }
        if !stream.host.is_empty() {
            parts.push(format!("ws-headers=Host:{}", stream.host));
        }
    }
}

fn surge_line(node: &Node) -> Option<String> {
    let cfg = &node.cfg;
    match node.kind.as_str() {
        "shadowsocks" => surfboard_line(node),
        "vmess" | "trojan" => {
            let stream = parse_stream(node);
            if !stream.unsupported.is_empty()
                || stream.reality
                || !matches!(stream.network.as_str(), "tcp" | "ws")
                || has_field_separator(&[&stream.path, &stream.host, &stream.sni])
            {
                return None;
            }
            let vmess = node.kind == "vmess";
            let mut parts = head(node, &node.kind);
            parts.push(if vmess {
                format!("username={}", node.uuid)
            } else {
                format!("password={}", node.password)
            });
            ws_parts(&mut parts, &stream, false);
            if stream.tls {
                // Trojan 本身就是 TLS，手册里它没有 tls 开关。
                if vmess {
                    parts.push("tls=true".to_owned());
                }
                tls_parts(&mut parts, &stream.sni, stream.insecure);
            }
            if vmess {
                parts.push("vmess-aead=true".to_owned());
            }
            parts.push("udp-relay=true".to_owned());
            Some(parts.join(", "))
        }
        "vless" => surge_vless_line(node),
        "hysteria2" => {
            let hints = tls_hints(cfg);
            if !hysteria2_obfs_password(cfg).is_empty() || has_field_separator(&[&hints.sni]) {
                return None;
            }
            let mut parts = head(node, "hysteria2");
            parts.push(format!("password={}", node.password));
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            Some(parts.join(", "))
        }
        "tuic" => {
            let hints = tls_hints(cfg);
            if has_field_separator(&[&hints.sni]) {
                return None;
            }
            let mut parts = head(node, "tuic-v5");
            parts.push(format!("uuid={}", node.uuid));
            parts.push(format!("password={}", node.password));
            parts.push("alpn=h3".to_owned());
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            parts.push("udp-relay=true".to_owned());
            Some(parts.join(", "))
        }
        "anytls" => {
            let hints = tls_hints(cfg);
            if is_anytls_reality(cfg) || has_field_separator(&[&hints.sni]) {
                return None;
            }
            let mut parts = head(node, "anytls");
            parts.push(format!("password={}", node.password));
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            Some(parts.join(", "))
        }
        "socks" | "http" => {
            let tls = cfg_bool(cfg, "tls");
            let socks = node.kind == "socks";
            let proto = match (socks, tls) {
                (true, true) => "socks5-tls",
                (true, false) => "socks5",
                (false, true) => "https",
                (false, false) => "http",
            };
            let mut parts = head(node, proto);
            parts.push(node.uuid.clone());
            parts.push(node.password.clone());
            if tls {
                let hints = tls_hints(cfg);
                if has_field_separator(&[&hints.sni]) {
                    return None;
                }
                tls_parts(&mut parts, &hints.sni, hints.insecure);
            }
            if socks {
                parts.push(format!("udp-relay={}", socks_udp(node)));
            }
            Some(parts.join(", "))
        }
        _ => None,
    }
}

/// Surge 手册 VLESS 一节列出的组合；其余跳过。
fn surge_vless_line(node: &Node) -> Option<String> {
    let stream = parse_stream(node);
    if !stream.unsupported.is_empty() {
        return None;
    }
    let network = stream.network.as_str();
    if !matches!(network, "tcp" | "ws" | "httpupgrade" | "grpc" | "xhttp") {
        return None;
    }
    let secured = stream.tls || stream.reality;
    if (matches!(network, "ws" | "httpupgrade") && stream.reality)
        || (network == "grpc" && !secured)
    {
        return None;
    }
    if !stream.flow.is_empty() && (network != "tcp" || !secured) {
        return None;
    }
    if has_field_separator(&[
        &stream.path,
        &stream.host,
        &stream.sni,
        &stream.public_key,
        &stream.short_id,
        &stream.service_name,
        &stream.mode,
        &stream.flow,
    ]) {
        return None;
    }
    let mut parts = head(node, "vless");
    parts.push(format!("username={}", node.uuid));
    if !stream.flow.is_empty() {
        parts.push(format!("flow={}", stream.flow));
    }
    if stream.reality {
        parts.push(format!("reality-public-key={}", stream.public_key));
        if !stream.short_id.is_empty() {
            parts.push(format!("reality-short-id={}", stream.short_id));
        }
    } else if stream.tls {
        parts.push("tls=true".to_owned());
    }
    if secured {
        tls_parts(&mut parts, &stream.sni, stream.insecure);
    }
    match network {
        "ws" | "httpupgrade" => ws_parts(&mut parts, &stream, true),
        "grpc" => {
            parts.push("grpc=true".to_owned());
            parts.push(format!("grpc-service-name={}", stream.service_name));
            parts.push(format!("grpc-authority={}", stream.host));
        }
        "xhttp" => {
            parts.push("xhttp=true".to_owned());
            parts.push(format!("xhttp-path={}", stream.path));
            parts.push(format!("xhttp-host={}", stream.host));
            if !stream.mode.is_empty() && stream.mode != "auto" {
                parts.push(format!("xhttp-mode={}", stream.mode));
            }
        }
        _ => {}
    }
    parts.push("udp-relay=true".to_owned());
    Some(parts.join(", "))
}

fn loon_tls_profile(fingerprint: &str) -> &'static str {
    match fingerprint.trim().to_ascii_lowercase().as_str() {
        "chrome" => "chrome",
        "safari" | "ios" => "safari-ios18",
        _ => "",
    }
}

fn loon_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('"', ""))
}

fn loon_field(text: &str) -> String {
    if text.contains(',') {
        loon_quote(text)
    } else {
        text.to_owned()
    }
}

fn loon_line(node: &Node) -> Option<String> {
    let cfg = &node.cfg;
    let name = &node.name;
    let (host, port) = (&node.host, node.port);
    match node.kind.as_str() {
        "shadowsocks" => {
            let method = ss_method(cfg);
            (!method.starts_with("2022-")).then(|| {
                format!(
                    "{name} = Shadowsocks,{host},{port},{method},{},udp=true",
                    loon_quote(&node.password)
                )
            })
        }
        "vmess" | "vless" | "trojan" => {
            let stream = parse_stream(node);
            if !stream.unsupported.is_empty() || !matches!(stream.network.as_str(), "tcp" | "ws") {
                return None;
            }
            let (proto, credential) = match node.kind.as_str() {
                "vmess" => ("VMess", &node.uuid),
                "vless" => ("VLESS", &node.uuid),
                _ => ("Trojan", &node.password),
            };
            let mut parts = vec![format!("{name} = {proto}"), host.clone(), port.to_string()];
            if node.kind == "vmess" {
                parts.push("auto".to_owned());
            }
            parts.push(loon_quote(credential));
            parts.push(format!("transport={}", stream.network));
            if node.kind == "vmess" {
                parts.push("alterId=0".to_owned());
            }
            if node.kind == "vless" && !stream.flow.is_empty() {
                parts.push(format!("flow={}", stream.flow));
            }
            if stream.network == "ws" {
                parts.push(format!("path={}", loon_field(&stream.path)));
                if !stream.host.is_empty() {
                    parts.push(format!("host={}", loon_field(&stream.host)));
                }
            }
            loon_stream_security(&mut parts, &node.kind, &stream);
            parts.push("udp=true".to_owned());
            Some(parts.join(","))
        }
        "hysteria2" => {
            let hints = tls_hints(cfg);
            let mut parts = vec![
                format!("{name} = Hysteria2"),
                host.clone(),
                port.to_string(),
                loon_quote(&node.password),
            ];
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            let obfs = hysteria2_obfs_password(cfg);
            if !obfs.is_empty() {
                parts.push(format!("salamander-password={obfs}"));
            }
            parts.push("udp=true".to_owned());
            Some(parts.join(","))
        }
        "anytls" => {
            if is_anytls_reality(cfg) {
                return None;
            }
            let hints = tls_hints(cfg);
            let mut parts = vec![
                format!("{name} = AnyTLS"),
                host.clone(),
                port.to_string(),
                loon_quote(&node.password),
            ];
            tls_parts(&mut parts, &hints.sni, hints.insecure);
            let profile = loon_tls_profile(&anytls_fingerprint(cfg));
            if !profile.is_empty() {
                parts.push(format!("tls-profile={profile}"));
            }
            parts.push("udp=true".to_owned());
            Some(parts.join(","))
        }
        "http" => {
            let scheme = if cfg_bool(cfg, "tls") {
                "https"
            } else {
                "http"
            };
            Some(format!(
                "{name} = {scheme},{host},{port},{},{}",
                node.uuid,
                loon_quote(&node.password)
            ))
        }
        "socks" => {
            let mut parts = vec![
                format!("{name} = socks5"),
                host.clone(),
                port.to_string(),
                node.uuid.clone(),
                loon_quote(&node.password),
            ];
            if cfg_bool(cfg, "tls") {
                parts.push("over-tls=true".to_owned());
            }
            parts.push(format!("udp={}", socks_udp(node)));
            Some(parts.join(","))
        }
        _ => None,
    }
}

fn loon_stream_security(parts: &mut Vec<String>, kind: &str, stream: &Stream) {
    let over_tls = kind == "vmess" || kind == "vless";
    let profile = loon_tls_profile(&stream.fingerprint);
    if stream.reality {
        parts.push(format!("public-key={}", loon_quote(&stream.public_key)));
        if !stream.short_id.is_empty() {
            parts.push(format!("short-id={}", stream.short_id));
        }
        if over_tls {
            parts.push("over-tls=true".to_owned());
        }
        if !stream.sni.is_empty() {
            parts.push(format!("sni={}", stream.sni));
        }
    } else if stream.tls {
        if over_tls {
            parts.push("over-tls=true".to_owned());
        }
        tls_parts(parts, &stream.sni, stream.insecure);
    } else {
        if over_tls {
            parts.push("over-tls=false".to_owned());
        }
        return;
    }
    if !profile.is_empty() {
        parts.push(format!("tls-profile={profile}"));
    }
}

/// IPv6 地址加方括号（与 Go `net.JoinHostPort` 一致）。
fn join_host_port(host: &str, port: i64) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn qx_tls_parts(parts: &mut Vec<String>, sni: &str, insecure: bool, reality: bool) {
    if !reality {
        parts.push(format!("tls-verification={}", !insecure));
    }
    if !sni.is_empty() {
        parts.push(format!("tls-host={sni}"));
    }
}

fn qx_tail(parts: &mut Vec<String>, udp: bool, name: &str) {
    parts.push("fast-open=false".to_owned());
    parts.push(format!("udp-relay={udp}"));
    parts.push(format!("tag={name}"));
}

fn quantumult_x_line(node: &Node) -> Option<String> {
    let cfg = &node.cfg;
    let addr = join_host_port(&node.host, node.port);
    match node.kind.as_str() {
        "shadowsocks" => {
            let method = ss_method(cfg);
            if method.starts_with("2022-") {
                return None;
            }
            let mut parts = vec![
                format!("shadowsocks={addr}"),
                format!("method={method}"),
                format!("password={}", node.password),
            ];
            qx_tail(&mut parts, true, &node.name);
            Some(parts.join(", "))
        }
        "vmess" | "vless" | "trojan" => {
            let stream = parse_stream(node);
            if !stream.unsupported.is_empty() || !matches!(stream.network.as_str(), "tcp" | "ws") {
                return None;
            }
            if stream.reality && (node.kind != "vless" || stream.network != "tcp") {
                return None;
            }
            if has_field_separator(&[
                &stream.path,
                &stream.host,
                &stream.sni,
                &stream.public_key,
                &stream.short_id,
                &stream.flow,
            ]) {
                return None;
            }
            let secure = stream.tls || stream.reality;
            let mut parts = match node.kind.as_str() {
                "vmess" => vec![
                    format!("vmess={addr}"),
                    "method=chacha20-ietf-poly1305".to_owned(),
                    format!("password={}", node.uuid),
                ],
                "vless" => vec![
                    format!("vless={addr}"),
                    "method=none".to_owned(),
                    format!("password={}", node.uuid),
                ],
                _ => vec![
                    format!("trojan={addr}"),
                    format!("password={}", node.password),
                ],
            };
            let ws = stream.network == "ws";
            if ws {
                parts.push(if secure { "obfs=wss" } else { "obfs=ws" }.to_owned());
                parts.push(format!("obfs-host={}", stream.host));
                parts.push(format!("obfs-uri={}", stream.path));
            } else if secure && node.kind == "trojan" {
                parts.push("over-tls=true".to_owned());
            } else if secure {
                parts.push("obfs=over-tls".to_owned());
            }
            if secure {
                let mut sni = stream.sni.clone();
                // wss 的 SNI 缺省跟 obfs-host，这里写明服务器地址。
                if sni.is_empty() && ws && !stream.host.eq_ignore_ascii_case(&node.host) {
                    sni.clone_from(&node.host);
                }
                qx_tls_parts(&mut parts, &sni, stream.insecure, stream.reality);
            }
            if stream.reality {
                parts.push(format!("reality-base64-pubkey={}", stream.public_key));
                if !stream.short_id.is_empty() {
                    parts.push(format!("reality-hex-shortid={}", stream.short_id));
                }
            }
            if node.kind == "vless" && !stream.flow.is_empty() {
                parts.push(format!("vless-flow={}", stream.flow));
            }
            qx_tail(&mut parts, true, &node.name);
            Some(parts.join(", "))
        }
        "socks" | "http" => {
            let socks = node.kind == "socks";
            let mut parts = vec![
                format!("{}={addr}", if socks { "socks5" } else { "http" }),
                format!("username={}", node.uuid),
                format!("password={}", node.password),
            ];
            if cfg_bool(cfg, "tls") {
                let hints = tls_hints(cfg);
                if has_field_separator(&[&hints.sni]) {
                    return None;
                }
                parts.push("over-tls=true".to_owned());
                qx_tls_parts(&mut parts, &hints.sni, hints.insecure, false);
            }
            qx_tail(&mut parts, socks && socks_udp(node), &node.name);
            Some(parts.join(", "))
        }
        _ => None,
    }
}
