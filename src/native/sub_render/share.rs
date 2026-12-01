//! SIP008（Shadowsocks JSON）与 Shadowrocket（状态行 + URI 的 base64）。
//! 照搬Pandora `render/sip008.go`、`shadowrocket.go`；Shadowrocket 的节点 URI 仍用 7Board 旧写法。

use super::stream::ss_method;
use super::{ClashNode, Node, SubStatus, bytes_f64, subscription_base64, subscription_uri};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// 与 Go `encoding/json` 一致：字符串转义，并把 `<`、`>`、`&` 写成 `<` 一类。
fn json_string(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_else(|_| "\"\"".to_owned())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// 稳定的 UUID 形状 id（同一节点每次一样）。Pandora用 UUID v5，7Board 没有 v5，改用 sha256 派生。
fn sip008_id(node: &Node) -> String {
    let digest = Sha256::digest(format!("{}:{}#{}", node.host, node.port, node.name).as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn sip008_server(node: &Node) -> Option<String> {
    if node.kind != "shadowsocks" {
        return None;
    }
    let method = ss_method(&node.cfg);
    if method.starts_with("2022-") {
        return None;
    }
    Some(format!(
        "    {{\n      \"id\": {},\n      \"remarks\": {},\n      \"server\": {},\n      \"server_port\": {},\n      \"password\": {},\n      \"method\": {}\n    }}",
        json_string(&sip008_id(node)),
        json_string(&node.name),
        json_string(&node.host),
        node.port,
        json_string(&node.password),
        json_string(&method)
    ))
}

/// 键顺序与Pandora的结构体一致（id、remarks、server、server_port、password、method），两格缩进。
pub(super) fn render_sip008(nodes: &[Node], status: &SubStatus) -> (&'static str, String) {
    let real = nodes
        .iter()
        .filter(|node| !node.info)
        .filter_map(sip008_server)
        .collect::<Vec<_>>();
    let mut servers = Vec::new();
    if !real.is_empty() {
        servers.extend(
            nodes
                .iter()
                .filter(|node| node.info)
                .filter_map(sip008_server),
        );
    }
    servers.extend(real);
    let mut body = String::from("{\n  \"version\": 1,\n  \"servers\": ");
    if servers.is_empty() {
        body.push_str("[]");
    } else {
        body.push_str("[\n");
        body.push_str(&servers.join(",\n"));
        body.push_str("\n  ]");
    }
    if status.total > 0 {
        let used = status.upload.saturating_add(status.download);
        let remaining = status.total.saturating_sub(used).max(0);
        let _ = write!(
            body,
            ",\n  \"bytes_used\": {used},\n  \"bytes_remaining\": {remaining}"
        );
    }
    body.push_str("\n}");
    ("application/json; charset=utf-8", body)
}

/// Shadowrocket 首行状态：上传、下载、总量（GB，两位小数）与到期日。
fn status_line(status: &SubStatus) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let total = if status.total > 0 {
        format!("{:.2}GB", bytes_f64(status.total) / GB)
    } else {
        "∞".to_owned()
    };
    format!(
        "STATUS=🚀↑:{:.2}GB,↓:{:.2}GB,TOT:{total}💡Expires:{}",
        bytes_f64(status.upload) / GB,
        bytes_f64(status.download) / GB,
        status.expire_date.as_deref().unwrap_or("N/A")
    )
}

/// 节点 URI 用旧写法；新渲染翻译不了的节点（如 SS2022、hysteria v1）也照旧给出，
/// 免得 Shadowrocket 用户比原来的 base64 少节点。名字用前处理后的（协议前缀、去重）。
pub(super) fn render_shadowrocket(
    nodes: &[Node],
    sources: &[ClashNode],
    status: &SubStatus,
) -> (&'static str, String) {
    let mut real = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let name = nodes
            .iter()
            .find(|node| node.source == Some(index))
            .map_or(source.name.as_str(), |node| node.name.as_str());
        if let Some(uri) = subscription_uri(
            &source.kind,
            name,
            &source.host,
            source.port,
            &source.policy,
            &source.credential,
        ) {
            real.push(uri);
        }
    }
    let mut lines = Vec::new();
    if !real.is_empty() {
        let policy: Value = json!({"method": "aes-128-gcm"});
        for node in nodes.iter().filter(|node| node.info) {
            if let Some(uri) = subscription_uri(
                "shadowsocks",
                &node.name,
                "127.0.0.1",
                1,
                &policy,
                &node.password,
            ) {
                lines.push(uri);
            }
        }
    }
    lines.extend(real);
    let body = format!("{}\n{}", status_line(status), lines.join("\n"));
    (
        "text/plain; charset=utf-8",
        subscription_base64(body.as_bytes(), false, true),
    )
}
