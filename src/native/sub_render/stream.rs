//! 读内核字段的小工具与传输参数解析（照搬Pandora `render/opts.go`）。

use super::{JsonMap, Node};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 非空字符串取值，否则给缺省值。
pub(super) fn cfg_str(cfg: &JsonMap, key: &str, default: &str) -> String {
    match cfg.get(key) {
        Some(Value::String(value)) if !value.is_empty() => value.clone(),
        _ => default.to_owned(),
    }
}

/// 布尔：true、大于 0 的数、"true"/"1"。
pub(super) fn cfg_bool(cfg: &JsonMap, key: &str) -> bool {
    match cfg.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number > 0.0),
        Some(Value::String(value)) => matches!(value.trim(), "true" | "1"),
        _ => false,
    }
}

/// 字符串数组，或单个字符串。
pub(super) fn cfg_strings(cfg: &JsonMap, key: &str) -> Vec<String> {
    match cfg.get(key) {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(value)) => vec![value.clone()],
        _ => Vec::new(),
    }
}

/// 多个候选值时按用户与节点稳定地挑一个（同一用户每次拉到同一个）。
pub(super) fn pick_for_user(values: &[String], purpose: &str, uuid: &str, node: &Node) -> String {
    let values = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    match values.len() {
        0 => String::new(),
        1 => values[0].to_owned(),
        len => {
            let digest = Sha256::digest(
                format!("{purpose}\0{uuid}\0{}\0{}", node.host, node.port).as_bytes(),
            );
            let mut head = [0_u8; 8];
            head.copy_from_slice(&digest[..8]);
            let index = u64::from_be_bytes(head) % len as u64;
            values[usize::try_from(index).unwrap_or_default()].to_owned()
        }
    }
}

/// 传输与安全参数。
#[derive(Clone, Debug, Default)]
pub(super) struct Stream {
    pub network: String,
    pub tls: bool,
    pub reality: bool,
    pub sni: String,
    pub insecure: bool,
    pub fingerprint: String,
    pub flow: String,
    pub public_key: String,
    pub short_id: String,
    pub host: String,
    pub path: String,
    pub service_name: String,
    pub mode: String,
    /// 非空表示这个组合连不上，值是原因。
    pub unsupported: String,
}

pub(super) fn parse_stream(node: &Node) -> Stream {
    let cfg = &node.cfg;
    let mut network = cfg_str(cfg, "network", "tcp").trim().to_ascii_lowercase();
    if matches!(network.as_str(), "kcp" | "mkcp" | "m-kcp") {
        "mkcp".clone_into(&mut network);
    }
    let reality = cfg_str(cfg, "security", "").eq_ignore_ascii_case("reality");
    let tls = !reality && (node.kind == "trojan" || cfg_bool(cfg, "tls"));
    let mut stream = Stream {
        network,
        tls,
        reality,
        fingerprint: cfg_str(cfg, "fingerprint", ""),
        flow: cfg_str(cfg, "flow", ""),
        ..Stream::default()
    };
    if reality {
        stream.sni = pick_for_user(&cfg_strings(cfg, "server_names"), "sni", &node.uuid, node);
        stream.public_key = cfg_str(cfg, "public_key", "");
        stream.short_id = pick_for_user(&cfg_strings(cfg, "short_ids"), "sid", &node.uuid, node);
        if stream.fingerprint.is_empty() {
            "chrome".clone_into(&mut stream.fingerprint);
        }
    } else if tls {
        stream.sni = cfg_str(cfg, "server_name", "");
        stream.insecure = cfg_bool(cfg, "allow_insecure");
        if stream.fingerprint.is_empty() {
            "chrome".clone_into(&mut stream.fingerprint);
        }
    }
    stream.host = cfg_str(cfg, "host", &node.host);
    match stream.network.as_str() {
        "ws" | "httpupgrade" => {
            stream.path = cfg_str(cfg, "ws_path", &cfg_str(cfg, "path", "/"));
        }
        "h2" => {
            stream.path = cfg_str(cfg, "path", "/");
            if !stream.tls && !stream.reality {
                "h2 没有 TLS 也没有 REALITY，客户端连不上".clone_into(&mut stream.unsupported);
            }
        }
        "xhttp" => {
            stream.path = cfg_str(cfg, "path", "/");
            stream.mode = cfg_str(cfg, "mode", "auto");
        }
        "grpc" => {
            let path = cfg_str(cfg, "grpc_path", "");
            let path = path.trim();
            if path.is_empty() {
                stream.service_name = cfg_str(cfg, "grpc_service_name", "GunService")
                    .trim_matches('/')
                    .to_owned();
                if stream.service_name.is_empty() {
                    "GunService".clone_into(&mut stream.service_name);
                }
            } else if let Some(service) = path
                .strip_prefix('/')
                .and_then(|value| value.strip_suffix("/Tun"))
                .filter(|value| !value.is_empty())
            {
                service.clone_into(&mut stream.service_name);
            } else {
                "自定义 gRPC 路径客户端填不出".clone_into(&mut stream.unsupported);
            }
        }
        _ => {}
    }
    stream
}

/// gRPC 的 :authority 与节点要求的 Host 不同时，大多数客户端设不了 :authority。
pub(super) fn grpc_authority_mismatch(node: &Node, stream: &Stream) -> bool {
    let authority = if (stream.tls || stream.reality) && !stream.sni.is_empty() {
        stream.sni.as_str()
    } else {
        node.host.as_str()
    };
    !(authority.eq_ignore_ascii_case(&stream.host)
        || (stream.reality && authority.eq_ignore_ascii_case(&stream.sni)))
}

/// hysteria2 / tuic / anytls / naive 等直接 TLS 协议的 SNI 与证书校验。
pub(super) struct TlsHints {
    pub sni: String,
    pub insecure: bool,
}

pub(super) fn tls_hints(cfg: &JsonMap) -> TlsHints {
    TlsHints {
        sni: cfg_str(cfg, "server_name", ""),
        insecure: cfg_bool(cfg, "allow_insecure"),
    }
}

/// salamander 混淆密码；没开混淆是空串。
pub(super) fn hysteria2_obfs_password(cfg: &JsonMap) -> String {
    if let Some(Value::Object(obfs)) = cfg.get("obfs") {
        let kind = cfg_str(obfs, "type", "");
        if kind.is_empty() || kind.eq_ignore_ascii_case("salamander") {
            return cfg_str(obfs, "password", "");
        }
        return String::new();
    }
    cfg_str(cfg, "obfs_password", "")
}

pub(super) fn anytls_fingerprint(cfg: &JsonMap) -> String {
    cfg_str(cfg, "fingerprint", "chrome")
}

pub(super) fn is_anytls_reality(cfg: &JsonMap) -> bool {
    cfg_str(cfg, "security", "").eq_ignore_ascii_case("reality")
}

pub(super) fn mieru_transport(cfg: &JsonMap) -> &'static str {
    if cfg_str(cfg, "transport", "").eq_ignore_ascii_case("udp") {
        "UDP"
    } else {
        "TCP"
    }
}

pub(super) fn ss_method(cfg: &JsonMap) -> String {
    cfg_str(cfg, "method", "aes-256-gcm")
}
