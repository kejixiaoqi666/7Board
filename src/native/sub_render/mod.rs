//! 订阅多格式渲染：格式判定、前处理与各客户端写法照搬Pandora（Pandora `render` 包）。
//!
//! 节点先由 `kernel` 把 XBoard 形状的 `protocol_policy` 翻译成内核字段名，各格式只读翻译后的字段。
//! 连不上的组合整条跳过，不让一条坏节点拖垮整份订阅。URI / base64 / raw / json / mbox 仍走旧的
//! `subscription_uri` 与 `subscription_singbox`，这里只管Pandora有、7Board 原来没有的格式。

use super::*;

mod clash;
mod clash_rules;
mod kernel;
mod lines;
mod share;
mod singbox;
mod stream;

/// 客户端格式（Pandora的 11 种里，URI 由旧渲染器出）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubFormat {
    ClashMeta,
    ClashPremium,
    Stash,
    Singbox,
    Shadowrocket,
    Loon,
    Surfboard,
    Surge,
    QuantumultX,
    Sip008,
}

/// 判定结果：新格式，或交回旧渲染器（URI 一类与认不出的 UA）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Detected {
    Format(SubFormat),
    Legacy,
}

/// 用户用量与到期，显示用（字节数，不涉及金额）。
#[derive(Clone, Debug, Default)]
pub(crate) struct SubStatus {
    pub upload: i64,
    pub download: i64,
    pub total: i64,
    /// `YYYY-MM-DD`；长期有效为 None。
    pub expire_date: Option<String>,
}

/// 后台订阅设置里与渲染有关的三个开关。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SubOptions {
    pub show_info: bool,
    pub protocol_prefix: bool,
    pub clash_fake_ip: bool,
}

/// 渲染输入。
pub(crate) struct SubRequest<'a> {
    pub format: SubFormat,
    pub nodes: &'a [ClashNode],
    pub status: SubStatus,
    pub options: SubOptions,
    pub user_agent: &'a str,
    /// Surge / Surfboard 托管配置头里的订阅链接；空串时去掉那一行。
    pub subscribe_url: String,
}

/// 翻译后的节点（内核字段名）。
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub cfg: JsonMap,
    /// 代理 UUID（vless/vmess/tuic 的 uuid）。
    pub uuid: String,
    /// 作密码用的值：节点配了固定密码就用它，否则是代理 UUID。
    pub password: String,
    /// 原始节点下标，URI 一类仍用旧写法；信息节点为 None。
    pub source: Option<usize>,
    pub info: bool,
}

pub(crate) type JsonMap = serde_json::Map<String, Value>;

/// 按显式 `target`/`flag` 与 UA 判定格式。显式值是旧 target（raw、json、mbox、base64 等）或认不出时
/// 交回旧渲染器；没有显式值时按 UA，认不出也交回旧渲染器（7Board 一直缺省给 base64）。
pub(crate) fn detect_format(user_agent: &str, explicit: Option<&str>) -> Detected {
    let ua = user_agent.to_ascii_lowercase();
    if let Some(explicit) = explicit.map(|value| value.trim().to_ascii_lowercase())
        && !explicit.is_empty()
    {
        return detect_explicit(&explicit, &ua);
    }
    detect_user_agent(&ua)
}

fn detect_explicit(explicit: &str, ua: &str) -> Detected {
    use SubFormat::*;
    let format = match explicit {
        "clash" | "yaml" => {
            if ua.contains("stash") {
                Stash
            } else {
                clash_flavor(ua)
            }
        }
        "meta" | "clashmeta" | "clash-meta" | "mihomo" | "verge" => ClashMeta,
        "stash" => Stash,
        "clash-premium" | "premium" => ClashPremium,
        "singbox" | "sing-box" | "singbox-json" | "hiddify" | "karing" => Singbox,
        "shadowrocket" => Shadowrocket,
        "loon" => Loon,
        "surfboard" => Surfboard,
        "surge" => Surge,
        "quantumultx" | "quantumult" | "quantumult-x" | "quantumult x" | "quantumult%20x"
        | "quanx" | "qx" => QuantumultX,
        "sip008" | "shadowsocks" => Sip008,
        _ => return Detected::Legacy,
    };
    Detected::Format(format)
}

fn detect_user_agent(ua: &str) -> Detected {
    use SubFormat::*;
    let has = |needles: &[&str]| needles.iter().any(|needle| ua.contains(needle));
    let format = if has(&[
        "sing-box", "sfi/", "sfa/", "sfm/", "sft/", "hiddify", "karing",
    ]) {
        Singbox
    } else if has(&["shadowrocket"]) {
        Shadowrocket
    } else if has(&["loon"]) {
        Loon
    } else if has(&["surfboard"]) {
        Surfboard
    } else if has(&["surge"]) {
        Surge
    } else if has(&["quantumult"]) {
        QuantumultX
    } else if has(&["stash"]) {
        Stash
    } else if has(&["shadowsocks"]) && !has(&["shadowsocksx", "shadowsocksr"]) {
        Sip008
    } else if has(&[
        "v2rayn",
        "v2rayng",
        "v2rayu",
        "qv2ray",
        "nekobox",
        "nekoray",
        "matsuri",
        "sagernet",
        "streisand",
        "potatso",
        "oneclick",
        "shadowsocks",
    ]) {
        return Detected::Legacy;
    } else if has(&["clash", "mihomo", "meta", "flclash", "nyanpasu", "nextin"]) {
        clash_flavor(ua)
    } else {
        return Detected::Legacy;
    };
    Detected::Format(format)
}

/// 拿不准的「clash」给 Premium；mihomo 系客户端的标记一律给 Meta。
fn clash_flavor(ua: &str) -> SubFormat {
    const META: [&str; 9] = [
        "meta",
        "mihomo",
        "verge",
        "flclash",
        "nyanpasu",
        "openclash",
        "koala",
        "clashmi",
        "nextin",
    ];
    if META.iter().any(|marker| ua.contains(marker)) {
        SubFormat::ClashMeta
    } else if ua.contains("clash") {
        SubFormat::ClashPremium
    } else {
        SubFormat::ClashMeta
    }
}

/// 渲染一份订阅，返回 (Content-Type, 正文)。
pub(crate) fn render_subscription(req: &SubRequest<'_>) -> (&'static str, String) {
    let nodes = prepare(req);
    match req.format {
        SubFormat::ClashMeta | SubFormat::ClashPremium | SubFormat::Stash => {
            clash::render(&nodes, req.format, req.options.clash_fake_ip)
        }
        SubFormat::Singbox => singbox::render(&nodes, req.user_agent),
        SubFormat::Surge => lines::render_surge(&nodes, &req.subscribe_url),
        SubFormat::Surfboard => lines::render_surfboard(&nodes, &req.subscribe_url),
        SubFormat::Loon => lines::render_loon(&nodes),
        SubFormat::QuantumultX => lines::render_quantumult_x(&nodes),
        SubFormat::Sip008 => share::render_sip008(&nodes, &req.status),
        SubFormat::Shadowrocket => share::render_shadowrocket(&nodes, req.nodes, &req.status),
    }
}

const fn line_format(format: SubFormat) -> bool {
    matches!(
        format,
        SubFormat::Loon | SubFormat::Surfboard | SubFormat::Surge | SubFormat::QuantumultX
    )
}

fn protocol_prefix(kind: &str) -> &'static str {
    match kind {
        "shadowsocks" => "[ss]",
        "vmess" => "[vmess]",
        "vless" => "[vless]",
        "trojan" => "[trojan]",
        "hysteria2" => "[Hy2]",
        "tuic" => "[tuic]",
        "anytls" => "[anytls]",
        "socks" => "[socks]",
        "http" => "[http]",
        "naive" => "[naive]",
        "mieru" => "[mieru]",
        _ => "",
    }
}

/// 前处理：翻译 → 协议前缀 → 信息节点插最前 → 一行格式的名字清洗 → 去重名。
fn prepare(req: &SubRequest<'_>) -> Vec<Node> {
    let mut nodes = req
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| kernel::to_kernel(node, index))
        .collect::<Vec<_>>();
    if req.options.protocol_prefix {
        for node in &mut nodes {
            node.name = format!("{}{}", protocol_prefix(&node.kind), node.name.trim());
        }
    }
    if req.options.show_info && !nodes.is_empty() {
        let password = nodes[0].uuid.clone();
        let info = info_lines(&req.status)
            .into_iter()
            .map(|line| info_node(line, &password))
            .collect::<Vec<_>>();
        nodes = info.into_iter().chain(nodes).collect();
    }
    if line_format(req.format) {
        for node in &mut nodes {
            node.name = line_safe_name(&node.name);
        }
    }
    unique_node_names(&mut nodes);
    nodes
}

fn info_node(name: String, password: &str) -> Node {
    let mut cfg = JsonMap::new();
    cfg.insert("method".to_owned(), Value::String("aes-128-gcm".to_owned()));
    Node {
        name,
        kind: "shadowsocks".to_owned(),
        host: "127.0.0.1".to_owned(),
        port: 1,
        cfg,
        uuid: password.to_owned(),
        password: password.to_owned(),
        source: None,
        info: true,
    }
}

/// 信息节点的文字：剩余流量、套餐到期（7Board 没有按套餐的下次重置日，不出那一行）。
pub(crate) fn info_lines(status: &SubStatus) -> Vec<String> {
    let remaining = if status.total > 0 {
        format_bytes((status.total - status.upload - status.download).max(0))
    } else {
        "不限".to_owned()
    };
    vec![
        format!("剩余流量：{remaining}"),
        format!(
            "套餐到期：{}",
            status.expire_date.as_deref().unwrap_or("长期有效")
        ),
    ]
}

/// 字节数换成 f64 只用于显示（不是金额）。
#[allow(clippy::cast_precision_loss)]
pub(crate) fn bytes_f64(bytes: i64) -> f64 {
    bytes as f64
}

/// 按 1024 进位写成两位小数（如 12.34 GB），只用于显示。
pub(crate) fn format_bytes(bytes: i64) -> String {
    const K: f64 = 1024.0;
    let value = bytes_f64(bytes);
    if value >= K * K * K * K {
        format!("{:.2} TB", value / (K * K * K * K))
    } else if value >= K * K * K {
        format!("{:.2} GB", value / (K * K * K))
    } else if value >= K * K {
        format!("{:.2} MB", value / (K * K))
    } else {
        format!("{:.2} KB", value / K)
    }
}

/// 一行一个节点的格式里，名字去掉会拆开字段的字符与行首注释符。
pub(crate) fn line_safe_name(name: &str) -> String {
    let replaced = name
        .chars()
        .map(|ch| match ch {
            '=' | ',' | '\r' | '\n' | '\t' => ' ',
            '"' => '\'',
            '[' => '【',
            ']' => '】',
            other => other,
        })
        .collect::<String>();
    let mut out = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let trimmed = out
            .trim_start_matches("//")
            .trim_start_matches(['#', ';'])
            .trim_start()
            .to_owned();
        if trimmed == out {
            break;
        }
        out = trimmed;
    }
    out
}

/// 字段值里有逗号或换行时，一行格式没有转义写法。
pub(crate) fn has_field_separator(values: &[&str]) -> bool {
    values.iter().any(|value| value.contains([',', '\r', '\n']))
}

const RESERVED_NAMES: [&str; 6] = [
    "direct",
    "block",
    "自动选择",
    "节点选择",
    "DIRECT",
    "REJECT",
];

/// 名字唯一且不与策略组、内置出站重名；重复的加「 · N」。
fn unique_node_names(nodes: &mut [Node]) {
    use std::collections::{HashMap, HashSet};
    let mut counts = HashMap::<String, usize>::new();
    for node in nodes.iter_mut() {
        if node.name.trim().is_empty() {
            "节点".clone_into(&mut node.name);
        }
        *counts.entry(node.name.clone()).or_default() += 1;
    }
    let keep = |name: &str| counts[name] == 1 && !RESERVED_NAMES.contains(&name);
    let mut used = nodes
        .iter()
        .filter(|node| keep(&node.name))
        .map(|node| node.name.clone())
        .collect::<HashSet<_>>();
    let mut next = HashMap::<String, usize>::new();
    for node in nodes.iter_mut() {
        if keep(&node.name) {
            continue;
        }
        let base = node.name.clone();
        let counter = next.entry(base.clone()).or_insert(0);
        loop {
            *counter += 1;
            let candidate = format!("{base} · {counter}");
            if used.insert(candidate.clone()) {
                node.name = candidate;
                break;
            }
        }
    }
}

/// 纯文本占位替换：从左到右扫，同一位置先试最长的键，替换进去的值不再参与替换。
pub(crate) fn fill_template(template: &str, values: &[(&str, &str)]) -> String {
    let mut keys = values.to_vec();
    keys.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)));
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    'scan: while !rest.is_empty() {
        for (key, value) in &keys {
            if let Some(after) = rest.strip_prefix(key) {
                out.push_str(value);
                rest = after;
                continue 'scan;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// 去掉含某个占位的整行。
pub(crate) fn drop_lines_with(template: &str, token: &str) -> String {
    template
        .split_inclusive('\n')
        .filter(|line| !line.contains(token))
        .collect()
}

#[cfg(test)]
mod tests;
