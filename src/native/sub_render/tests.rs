use super::*;
use serde_json::json;

fn source(kind: &str, name: &str, policy: Value) -> ClashNode {
    ClashNode {
        kind: kind.to_owned(),
        name: name.to_owned(),
        host: "node.example.com".to_owned(),
        port: 443,
        policy,
        credential: "11111111-2222-4333-8444-555555555555".to_owned(),
    }
}

fn sample() -> Vec<ClashNode> {
    vec![
        source(
            "vmess",
            "香港 01",
            json!({"network": "ws", "tls": 1, "server_name": "cdn.example.com",
                   "network_settings": {"path": "/ws", "headers": {"Host": "cdn.example.com"}}}),
        ),
        source("shadowsocks", "日本 02", json!({"cipher": "aes-128-gcm"})),
        source("trojan", "美国 03", json!({"server_name": "t.example.com"})),
        source(
            "hysteria2",
            "新加坡 04",
            json!({"server_name": "h.example.com", "obfs": {"open": true, "password": "ob"}}),
        ),
        // 翻译不了的节点：新格式跳过，Shadowrocket 走旧 URI 照给。
        source(
            "shadowsocks",
            "2022 节点",
            json!({"cipher": "2022-blake3-aes-128-gcm"}),
        ),
    ]
}

fn request<'a>(format: SubFormat, nodes: &'a [ClashNode], options: SubOptions) -> SubRequest<'a> {
    SubRequest {
        format,
        nodes,
        status: SubStatus {
            upload: 1 << 30,
            download: 1 << 30,
            total: 10 << 30,
            expire_date: Some("2027-01-01".to_owned()),
        },
        options,
        user_agent: "",
        subscribe_url: "https://panel.example.com/api/v1/client/subscribe?token=t".to_owned(),
    }
}

fn render(format: SubFormat, options: SubOptions) -> (&'static str, String) {
    let nodes = sample();
    render_subscription(&request(format, &nodes, options))
}

#[test]
fn detects_formats_from_user_agent_and_flag() {
    use SubFormat::*;
    let cases = [
        ("ClashforWindows/0.20", ClashPremium),
        ("clash.meta", ClashMeta),
        ("mihomo/1.18", ClashMeta),
        ("clash-verge/v2", ClashMeta),
        ("Stash/2.4", Stash),
        ("SFA/1.10 (sing-box 1.10)", Singbox),
        ("Shadowrocket/2070", Shadowrocket),
        ("Loon/3.2", Loon),
        ("Surfboard/2.24", Surfboard),
        ("Surge iOS/2920", Surge),
        ("Quantumult%20X/1.4", QuantumultX),
        ("ShadowsocksAndroid/5", Sip008),
    ];
    for (ua, want) in cases {
        assert_eq!(detect_format(ua, None), Detected::Format(want), "{ua}");
    }
    for ua in ["v2rayN/6.0", "curl/8", "", "ShadowsocksX-NG"] {
        assert_eq!(detect_format(ua, None), Detected::Legacy, "{ua}");
    }
    assert_eq!(
        detect_format("curl", Some("Surge")),
        Detected::Format(Surge)
    );
    assert_eq!(
        detect_format("Stash", Some("clash")),
        Detected::Format(Stash)
    );
    assert_eq!(detect_format("curl", Some("base64")), Detected::Legacy);
    assert_eq!(detect_format("Surge", Some("raw")), Detected::Legacy);
}

#[test]
fn clash_meta_fake_ip_switch_only_changes_dns() {
    let (kind, redir) = render(SubFormat::ClashMeta, SubOptions::default());
    assert!(
        kind.starts_with("text/yaml") || kind.contains("yaml"),
        "{kind}"
    );
    assert!(redir.contains("香港 01") && redir.contains("新加坡 04"));
    assert!(!redir.contains("2022 节点"));
    assert!(!redir.contains("fake-ip"));
    let (_, fake) = render(
        SubFormat::ClashMeta,
        SubOptions {
            clash_fake_ip: true,
            ..SubOptions::default()
        },
    );
    assert!(fake.contains("fake-ip"));
    let strip = |text: &str| text.split("\nproxies:").nth(1).map(str::to_owned);
    assert_eq!(strip(&redir), strip(&fake));
}

#[test]
fn premium_and_stash_render_groups() {
    for format in [SubFormat::ClashPremium, SubFormat::Stash] {
        let (_, body) = render(format, SubOptions::default());
        assert!(
            body.contains("节点选择") && body.contains("自动选择"),
            "{format:?}"
        );
        assert!(body.contains("美国 03"), "{format:?}");
    }
}

#[test]
fn singbox_is_valid_json_with_selector() {
    let (_, body) = render(SubFormat::Singbox, SubOptions::default());
    let doc: Value = serde_json::from_str(&body).expect("sing-box json");
    let outbounds = doc["outbounds"].as_array().expect("outbounds");
    assert!(outbounds.iter().any(|item| item["tag"] == "节点选择"));
    assert!(outbounds.iter().any(|item| item["tag"] == "香港 01"));
}

#[test]
fn surge_and_surfboard_managed_profiles() {
    let (_, surge) = render(SubFormat::Surge, SubOptions::default());
    assert!(surge.starts_with("#!MANAGED-CONFIG https://panel.example.com/"));
    assert!(surge.contains(
        "香港 01 = vmess, node.example.com, 443, username=11111111-2222-4333-8444-555555555555, ws=true, ws-path=/ws, ws-headers=Host:cdn.example.com, tls=true, sni=cdn.example.com, vmess-aead=true, udp-relay=true"
    ));
    // Surge 不支持 salamander，带混淆的 hy2 跳过；Surfboard 支持。
    assert!(!surge.contains("新加坡 04 ="));
    assert!(surge.contains("test-timeout = 5"));
    let (_, surfboard) = render(SubFormat::Surfboard, SubOptions::default());
    assert!(surfboard.contains("新加坡 04 = hysteria2, node.example.com, 443, password=11111111-2222-4333-8444-555555555555, sni=h.example.com, salamander-password=ob, udp-relay=true"));
    assert!(surfboard.contains("节点选择 = select, 自动选择, 香港 01"));
}

#[test]
fn managed_profile_without_url_drops_header() {
    let nodes = sample();
    let mut req = request(SubFormat::Surge, &nodes, SubOptions::default());
    req.subscribe_url.clear();
    let (_, body) = render_subscription(&req);
    assert!(!body.contains("MANAGED-CONFIG"));
    assert!(body.starts_with("\n[General]") || body.starts_with("[General]"));
}

#[test]
fn loon_and_quantumult_lines() {
    let (_, loon) = render(SubFormat::Loon, SubOptions::default());
    assert!(loon.contains(
        "日本 02 = Shadowsocks,node.example.com,443,aes-128-gcm,\"11111111-2222-4333-8444-555555555555\",udp=true"
    ));
    assert!(loon.ends_with('\n'));
    let (_, qx) = render(SubFormat::QuantumultX, SubOptions::default());
    assert!(qx.contains(
        "trojan=node.example.com:443, password=11111111-2222-4333-8444-555555555555, over-tls=true, tls-verification=true, tls-host=t.example.com, fast-open=false, udp-relay=true, tag=美国 03"
    ));
}

#[test]
fn info_nodes_and_prefix_switches() {
    let options = SubOptions {
        show_info: true,
        protocol_prefix: true,
        clash_fake_ip: false,
    };
    let (_, loon) = render(SubFormat::Loon, options);
    let first = loon.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("剩余流量：8.00 GB = Shadowsocks,127.0.0.1,1"),
        "{first}"
    );
    assert!(loon.contains("套餐到期：2027-01-01"));
    // 一行格式里 [ ] 换成全角，免得被当成段名。
    assert!(loon.contains("【ss】日本 02 = Shadowsocks"));
    // 没有真实节点时不出信息节点。
    let empty: Vec<ClashNode> = Vec::new();
    let (_, body) = render_subscription(&request(SubFormat::Loon, &empty, options));
    assert_eq!(body, "\n");
}

#[test]
fn sip008_keeps_key_order_and_usage() {
    let (kind, body) = render(SubFormat::Sip008, SubOptions::default());
    assert_eq!(kind, "application/json; charset=utf-8");
    let doc: Value = serde_json::from_str(&body).expect("sip008 json");
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["servers"].as_array().map(Vec::len), Some(1));
    assert_eq!(doc["bytes_used"], 2_i64 << 30);
    assert_eq!(doc["bytes_remaining"], 8_i64 << 30);
    let order = [
        "\"id\"",
        "\"remarks\"",
        "\"server\"",
        "\"server_port\"",
        "\"password\"",
        "\"method\"",
    ];
    let positions = order.map(|key| body.find(key).unwrap_or(usize::MAX));
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?}"
    );
    let empty: Vec<ClashNode> = Vec::new();
    let (_, body) = render_subscription(&request(SubFormat::Sip008, &empty, SubOptions::default()));
    assert!(body.contains("\"servers\": []"));
}

#[test]
fn shadowrocket_keeps_legacy_only_nodes() {
    let (_, body) = render(SubFormat::Shadowrocket, SubOptions::default());
    // 名字没有前缀也不重名，期望正文 = 状态行 + 全部 5 条旧 URI（含新格式跳过的 2022 节点）。
    let nodes = sample();
    let uris = nodes
        .iter()
        .map(|node| {
            subscription_uri(
                &node.kind,
                &node.name,
                &node.host,
                node.port,
                &node.policy,
                &node.credential,
            )
            .expect("旧 URI")
        })
        .collect::<Vec<_>>();
    let plain = format!(
        "STATUS=🚀↑:1.00GB,↓:1.00GB,TOT:10.00GB💡Expires:2027-01-01\n{}",
        uris.join("\n")
    );
    assert_eq!(body, subscription_base64(plain.as_bytes(), false, true));
}

#[test]
fn fill_template_does_not_rescan_values() {
    let out = fill_template(
        "a {{proxies}} b {{proxy_groups}}",
        &[
            ("{{proxies}}", "{{proxy_groups}}"),
            ("{{proxy_groups}}", "G"),
        ],
    );
    assert_eq!(out, "a {{proxy_groups}} b G");
}

#[test]
fn line_safe_names_and_uniqueness() {
    assert_eq!(line_safe_name("# a=b,[c]"), "a b 【c】");
    let nodes = vec![
        source("shadowsocks", "同名", json!({"cipher": "aes-128-gcm"})),
        source("shadowsocks", "同名", json!({"cipher": "aes-128-gcm"})),
        source("shadowsocks", "DIRECT", json!({"cipher": "aes-128-gcm"})),
    ];
    let (_, body) = render_subscription(&request(SubFormat::Loon, &nodes, SubOptions::default()));
    assert!(body.contains("同名 · 1 =") && body.contains("同名 · 2 ="));
    assert!(body.contains("DIRECT · 1 ="));
}
