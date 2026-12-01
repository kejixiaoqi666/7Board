//! Flash/XBoard v2 wire compatibility helpers.
//!
//! The HTTP handlers live in `main.rs` because they need the panel schema and
//! database pool.  This module owns only the wire DTOs and the conversions
//! that must stay independent from SQL.  Keeping those conversions pure makes
//! it possible to verify the 7Node contract without a live database.

use crate::fabric::{MemberHeartbeat, TrafficRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Auth {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub machine_id: Option<i64>,
    #[serde(default)]
    pub node_id: Option<i64>,
    #[serde(default)]
    pub node_type: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct MemoryStatus {
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub used: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct FlashStatus {
    #[serde(default)]
    pub cpu: Option<f64>,
    #[serde(default)]
    pub mem: MemoryStatus,
    #[serde(default)]
    pub swap: MemoryStatus,
    #[serde(default)]
    pub disk: MemoryStatus,
    #[serde(default)]
    pub net: Option<NetworkStatus>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MachineStatusPayload {
    #[serde(flatten)]
    pub auth: Auth,
    #[serde(default)]
    pub cpu: Option<f64>,
    #[serde(default)]
    pub mem: MemoryStatus,
    #[serde(default)]
    pub swap: MemoryStatus,
    #[serde(default)]
    pub disk: MemoryStatus,
    #[serde(default)]
    pub net: Option<NetworkStatus>,
}

impl MachineStatusPayload {
    pub fn status(&self) -> FlashStatus {
        FlashStatus {
            cpu: self.cpu,
            mem: self.mem.clone(),
            swap: self.swap.clone(),
            disk: self.disk.clone(),
            net: self.net.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct NetworkStatus {
    #[serde(default)]
    pub in_speed: Option<f64>,
    #[serde(default)]
    pub out_speed: Option<f64>,
}

/// The payload emitted by 7Node's `/api/v2/server/report` call.  XBoard uses
/// string user IDs as object keys, while the runtime registry uses integers.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Report {
    #[serde(flatten)]
    pub auth: Auth,
    #[serde(default)]
    pub traffic: BTreeMap<String, [i64; 2]>,
    #[serde(default)]
    pub alive: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub online: BTreeMap<String, i64>,
    #[serde(default)]
    pub status: Option<FlashStatus>,
    #[serde(default)]
    pub metrics: Option<Value>,
}

/// Legacy UniProxy `/push` sends the per-user traffic map at the JSON root,
/// alongside the authentication fields.  It is deliberately separate from
/// [`Report`], whose v2 shape nests the map under `traffic`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LegacyTraffic {
    #[serde(flatten)]
    pub auth: Auth,
    #[serde(flatten)]
    pub traffic: BTreeMap<String, [i64; 2]>,
}

/// Legacy UniProxy `/alive` likewise sends the user-to-IP map at the JSON
/// root.  Keeping the map typed prevents malformed counters or IP lists from
/// being silently accepted as an empty report.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LegacyAlive {
    #[serde(flatten)]
    pub auth: Auth,
    #[serde(flatten)]
    pub alive: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct NodeFields {
    pub id: i64,
    pub machine_id: Option<i64>,
    pub node_type: String,
    pub server_port: i64,
    pub protocol_settings: Value,
    pub custom_outbounds: Value,
    pub custom_routes: Value,
    pub cert_config: Value,
    pub group_ids: Value,
    pub logical_id: i64,
    pub enabled: bool,
}

pub fn parse_json(raw: Option<&str>, fallback: Value) -> Value {
    raw.and_then(|value| serde_json::from_str(value).ok())
        .unwrap_or(fallback)
}

fn object_value(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn first_value(object: &Map<String, Value>, names: &[&str]) -> Option<Value> {
    names.iter().find_map(|name| object.get(*name).cloned())
}

fn first_string(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    first_value(object, names).and_then(|value| match value {
        Value::String(value) if !value.trim().is_empty() => Some(value),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|number| i64::try_from(number).ok()))
        .or_else(|| value.as_str().and_then(|number| number.trim().parse().ok()))
}

fn json_bandwidth_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Null => Some(0),
        Value::String(text) if text.trim().is_empty() => Some(0),
        other => json_i64(other),
    }
}

fn reality_like(settings: &Map<String, Value>) -> bool {
    ["private_key", "short_id", "dest", "server_port"]
        .iter()
        .any(|key| settings.contains_key(*key))
        || settings.get("reality").and_then(Value::as_object).is_some()
}

fn merge_object_values(base: &mut Map<String, Value>, overlay: &Map<String, Value>) {
    for (key, value) in overlay {
        base.insert(key.clone(), value.clone());
    }
}

fn normalized_tls(settings: &Map<String, Value>) -> Option<(i64, Value)> {
    let mut tls_settings = settings
        .get("tls_settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let tls_object = settings.get("tls").and_then(Value::as_object);
    if let Some(object) = tls_object {
        if tls_settings.is_empty() {
            tls_settings = object.clone();
        } else {
            let mut merged = object.clone();
            merge_object_values(&mut merged, &tls_settings);
            tls_settings = merged;
        }
    }
    if let Some(object) = settings.get("reality_settings").and_then(Value::as_object) {
        if tls_settings.is_empty() {
            tls_settings = object.clone();
        } else if reality_like(object) {
            merge_object_values(&mut tls_settings, object);
        }
    }

    let mode = match settings.get("tls") {
        Some(value) if value.is_object() => {
            if reality_like(&tls_settings) {
                2
            } else {
                1
            }
        }
        Some(value) => json_i64(value).unwrap_or_default(),
        None if !tls_settings.is_empty() && reality_like(&tls_settings) => 2,
        None if !tls_settings.is_empty() => 1,
        _ => return None,
    };
    Some((mode, Value::Object(tls_settings)))
}

/// Convert the JSON columns in `v2_server` to the response shape consumed by
/// 7Node's `NodeConfig`.
///
/// The current Rust 7Node deliberately deserializes this object with
/// `deny_unknown_fields`. The panel therefore emits the stable XBoard
/// `NodeSpec` vocabulary only. Panel-only metadata (`name`, `node_id`, and
/// `base_config`) belongs to the machine-node/handshake responses, while
/// legacy nested aliases are normalized into the typed fields below.
pub fn node_config(fields: &NodeFields, push_interval: u64, pull_interval: u64) -> Value {
    let settings = object_value(&fields.protocol_settings)
        .cloned()
        .unwrap_or_default();
    let listen_ip =
        first_string(&settings, &["listen_ip", "listenIP"]).unwrap_or_else(|| "::".to_owned());
    let network = first_string(&settings, &["network"]).unwrap_or_else(|| "tcp".to_owned());
    // An empty object and an absent value both mean "no transport settings"; 7Node's
    // strict decoder treats a non-null `{}` as an unsupported option.
    let network_settings = first_value(&settings, &["network_settings", "networkSettings"])
        .filter(|value| !value.as_object().is_some_and(Map::is_empty))
        .unwrap_or(Value::Null);

    let mut response = Map::new();
    response.insert("node_id".to_owned(), json!(fields.id));
    // XBoard stores both Hysteria generations under the legacy `hysteria`
    // type. Rust 7Node names the v2 runtime `hysteria2`; normalize only the
    // explicit v2 shape and leave v1 untouched for legacy clients.
    let protocol = if fields.node_type == "hysteria"
        && settings.get("version").and_then(json_i64) == Some(2)
    {
        "hysteria2"
    } else {
        fields.node_type.as_str()
    };
    response.insert("protocol".to_owned(), json!(protocol));
    // `v2_server.host` is the panel's public/subscription address. It is not
    // the runtime inbound host and must not be projected into the Rust node
    // config: the kernel treats an unpaired top-level host as unsupported.
    // Protocol-specific Host values still come from `protocol_settings` below.
    response.insert("listen_ip".to_owned(), json!(listen_ip));
    response.insert("server_port".to_owned(), json!(fields.server_port));
    response.insert("network".to_owned(), json!(network));
    response.insert("networkSettings".to_owned(), network_settings);
    response.insert(
        "base_config".to_owned(),
        json!({"push_interval": push_interval, "pull_interval": pull_interval}),
    );
    response.insert(
        "routes".to_owned(),
        first_value(&settings, &["routes"]).unwrap_or_else(|| Value::Array(Vec::new())),
    );
    response.insert(
        "custom_outbounds".to_owned(),
        normalize_array(fields.custom_outbounds.clone()),
    );
    response.insert(
        "custom_routes".to_owned(),
        normalize_array(fields.custom_routes.clone()),
    );
    response.insert(
        "cert_config".to_owned(),
        if fields.cert_config.is_null() {
            Value::Null
        } else {
            fields.cert_config.clone()
        },
    );

    // Flash stores some fields as nested objects (for example tls/obfs/
    // bandwidth), while 7Node decodes those into typed scalar fields. Emit
    // only fields accepted by the strict NodeSpec decoder. This avoids a
    // successful HTTP response followed by a client-side config rejection.
    if let Some((mode, tls_settings)) = normalized_tls(&settings) {
        response.insert("tls".to_owned(), json!(mode));
        if mode == 2 {
            // REALITY is the only Rust NodeSpec mode that consumes the
            // structured settings object. File TLS (mode 1) is represented by
            // cert_config plus the scalar server_name; keeping the nested
            // object would make the strict Rust adapter reject an otherwise
            // valid XBoard node as an unsupported option.
            response.insert("tls_settings".to_owned(), tls_settings);
        } else if let Some(server_name) = tls_settings
            .get("server_name")
            .filter(|value| value.is_string())
        {
            response.insert("server_name".to_owned(), server_name.clone());
        }
    }
    for (key, value) in settings {
        match key.as_str() {
            "network_settings" => {
                response
                    .entry("networkSettings".to_owned())
                    .or_insert(value);
            }
            "obfs_password" => {
                response.entry("obfs-password".to_owned()).or_insert(value);
            }
            "tls" | "tls_settings" => {
                // normalized_tls already emitted the Go-compatible fields.
            }
            "reality_settings" => {
                // normalized_tls maps REALITY into the typed tls_settings
                // object. The raw alias is not part of NodeSpec.
            }
            "bandwidth" => {
                if let Some(object) = value.as_object() {
                    if let Some(up) = object.get("up").and_then(json_bandwidth_i64) {
                        response.insert("up_mbps".to_owned(), json!(up));
                    }
                    if let Some(down) = object.get("down").and_then(json_bandwidth_i64) {
                        response.insert("down_mbps".to_owned(), json!(down));
                    }
                }
            }
            "obfs" => match value {
                Value::Object(object) => {
                    let enabled = object.get("open").and_then(Value::as_bool).unwrap_or(true);
                    if enabled {
                        if let Some(kind) = first_string(&object, &["type", "mode"]) {
                            response.insert("obfs".to_owned(), json!(kind));
                        }
                        if let Some(password) =
                            first_value(&object, &["password", "secret"]).filter(|v| !v.is_null())
                        {
                            response.insert("obfs-password".to_owned(), password);
                        }
                    }
                }
                other => {
                    response.insert("obfs".to_owned(), other);
                }
            },
            other if matches!(other, "up_mbps" | "down_mbps") => {
                if let Some(number) = json_bandwidth_i64(&value) {
                    response.insert(other.to_owned(), json!(number));
                }
            }
            other => {
                if node_spec_wire_field(other) {
                    response.entry(other.to_owned()).or_insert(value);
                }
            }
        }
    }
    response.insert(
        "networkSettings".to_owned(),
        response["networkSettings"].clone(),
    );
    Value::Object(response)
}

/// Fields accepted by `xboard-node-rust`'s strict `NodeSpec` decoder.
///
/// Keep this list explicit: passing arbitrary JSON from a panel column makes
/// the wire response look successful while a strict node rejects it locally.
fn node_spec_wire_field(key: &str) -> bool {
    matches!(
        key,
        "listen_ip"
            | "network"
            | "kernel_type"
            | "kernel_log_level"
            | "auto_tls"
            | "domain"
            | "cipher"
            | "plugin"
            | "plugin_opts"
            | "server_key"
            | "flow"
            | "decryption"
            | "server_name"
            | "version"
            | "up_mbps"
            | "down_mbps"
            | "padding_scheme"
            | "transport"
            | "traffic_pattern"
            | "multiplex"
            | "accept_proxy_protocol"
    )
}

fn normalize_array(value: Value) -> Value {
    match value {
        Value::Array(_) => value,
        Value::Null => Value::Array(Vec::new()),
        other => Value::Array(vec![other]),
    }
}

fn metric_u64(metrics: Option<&Value>, names: &[&str]) -> Option<u64> {
    let object = metrics?.as_object()?;
    names
        .iter()
        .find_map(|name| object.get(*name))
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_i64().and_then(|number| u64::try_from(number).ok()))
        })
}

fn parse_user_id(value: &str) -> Result<i64, String> {
    let id = value
        .trim()
        .parse::<i64>()
        .map_err(|_| "report_user_id_invalid".to_owned())?;
    if id <= 0 {
        return Err("report_user_id_must_be_positive".to_owned());
    }
    Ok(id)
}

fn sum_signed(mut values: impl Iterator<Item = i64>) -> Result<u64, String> {
    values.try_fold(0_u64, |total, value| {
        if value < 0 {
            return Err("report_counter_must_be_non_negative".to_owned());
        }
        total
            .checked_add(value as u64)
            .ok_or_else(|| "report_counter_overflow".to_owned())
    })
}

fn sum_u64(mut values: impl Iterator<Item = u64>) -> Result<u64, String> {
    values.try_fold(0_u64, |total, value| {
        total
            .checked_add(value)
            .ok_or_else(|| "report_counter_overflow".to_owned())
    })
}

pub fn traffic_records(report: &Report) -> Result<Vec<TrafficRecord>, String> {
    traffic_records_from_map(&report.traffic)
}

pub fn traffic_records_from_map(
    traffic: &BTreeMap<String, [i64; 2]>,
) -> Result<Vec<TrafficRecord>, String> {
    let mut records = Vec::with_capacity(traffic.len());
    for (user_id, values) in traffic {
        let id = parse_user_id(user_id)?;
        if values[0] < 0 || values[1] < 0 {
            return Err("report_counter_must_be_non_negative".to_owned());
        }
        records.push(TrafficRecord {
            user_id: id,
            upload_bytes: values[0] as u64,
            download_bytes: values[1] as u64,
        });
    }
    records.sort_by_key(|record| record.user_id);
    Ok(records)
}

pub fn heartbeat(
    report: &Report,
    logical_id: i64,
    member_id: i64,
    machine_id: Option<i64>,
    enabled: bool,
    accepted_at_unix: u64,
) -> Result<MemberHeartbeat, String> {
    if logical_id <= 0 || member_id <= 0 {
        return Err("report_identity_fields_invalid".to_owned());
    }
    let mut online_user_ids = report
        .online
        .iter()
        .filter_map(|(user_id, count)| (*count > 0).then_some(user_id.as_str()))
        .chain(
            report
                .online
                .is_empty()
                .then_some(report.alive.keys().map(String::as_str))
                .into_iter()
                .flatten(),
        )
        .map(parse_user_id)
        .collect::<Result<Vec<_>, _>>()?;
    online_user_ids.sort_unstable();
    online_user_ids.dedup();

    let mut online_user_device_counts = BTreeMap::new();
    for (user_id, devices) in &report.alive {
        let user_id = parse_user_id(user_id)?;
        let mut unique_devices = devices
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|device| !device.is_empty())
            .collect::<Vec<_>>();
        unique_devices.sort_unstable();
        unique_devices.dedup();
        if !unique_devices.is_empty() {
            online_user_device_counts
                .insert(user_id, unique_devices.len().min(u32::MAX as usize) as u32);
        }
    }
    // A modern report can carry connection counts without IP identities. Keep
    // that path useful while preserving exact distinct-device counts whenever
    // the legacy `alive` map is present.
    for (user_id, count) in &report.online {
        if *count > 0 {
            let user_id = parse_user_id(user_id)?;
            online_user_device_counts
                .entry(user_id)
                .or_insert((*count).min(u32::MAX as i64) as u32);
        }
    }

    let connections = sum_signed(report.online.values().copied().filter(|count| *count > 0))?;
    let records = traffic_records(report)?;
    let rx_bytes = sum_u64(records.iter().map(|record| record.upload_bytes))?;
    let tx_bytes = sum_u64(records.iter().map(|record| record.download_bytes))?;

    let cpu_millis = report
        .status
        .as_ref()
        .and_then(|status| status.cpu)
        .unwrap_or_default()
        .clamp(0.0, 1.0)
        .mul_add(1_000.0, 0.0) as u16;
    let memory_millis = report
        .status
        .as_ref()
        .and_then(|status| match (status.mem.total, status.mem.used) {
            (Some(total), Some(used)) if total > 0 => Some((used as f64 / total as f64) * 1_000.0),
            _ => None,
        })
        .unwrap_or_default()
        .clamp(0.0, 1_000.0) as u16;
    let node_epoch = metric_u64(report.metrics.as_ref(), &["node_epoch", "epoch"]).unwrap_or(1);

    Ok(MemberHeartbeat {
        logical_id,
        member_id,
        machine_id,
        node_epoch,
        ready: true,
        enabled,
        connections: connections.min(u32::MAX as u64) as u32,
        online_user_count: online_user_ids.len().min(u32::MAX as usize) as u32,
        online_user_ids,
        online_user_device_counts,
        rx_bytes,
        tx_bytes,
        cpu_millis,
        memory_millis,
        capacity_connections: metric_u64(
            report.metrics.as_ref(),
            &["capacity_connections", "connection_capacity"],
        )
        .unwrap_or(1_000)
        .clamp(1, u32::MAX as u64) as u32,
        observed_at_unix: Some(accepted_at_unix),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_preserves_protocol_extensions_and_normalizes_names() {
        let fields = NodeFields {
            id: 7,
            machine_id: None,
            node_type: "vless".to_owned(),
            server_port: 443,
            protocol_settings: json!({
                "network": "ws",
                "network_settings": {"path": "/edge"},
                "obfs_password": "secret",
                "reality_settings": {"public_key": "pk"}
            }),
            custom_outbounds: Value::Null,
            custom_routes: Value::Null,
            cert_config: Value::Null,
            group_ids: Value::Array(Vec::new()),
            logical_id: 7,
            enabled: true,
        };
        let value = node_config(&fields, 10, 20);
        assert_eq!(value["protocol"], "vless");
        assert_eq!(value["networkSettings"]["path"], "/edge");
        assert_eq!(value["obfs-password"], "secret");
        assert!(value.get("host").is_none());
        assert!(value.get("name").is_none());
        assert!(value.get("reality_settings").is_none());
    }

    #[test]
    fn config_omits_panel_address_and_empty_network_settings() {
        let fields = NodeFields {
            id: 9,
            machine_id: None,
            node_type: "shadowsocks".to_owned(),
            server_port: 19101,
            protocol_settings: json!({
                "host": "edge.example.invalid",
                "port": "19101",
                "cipher": "aes-128-gcm",
                "network_settings": {}
            }),
            custom_outbounds: Value::Null,
            custom_routes: Value::Null,
            cert_config: Value::Null,
            group_ids: Value::Array(Vec::new()),
            logical_id: 9,
            enabled: true,
        };
        let value = node_config(&fields, 10, 20);
        assert!(value.get("host").is_none(), "{value}");
        assert!(value["networkSettings"].is_null(), "{value}");
        assert_eq!(value["cipher"], "aes-128-gcm");
    }

    #[test]
    fn config_normalizes_nested_flash_protocol_settings_for_go() {
        let fields = NodeFields {
            id: 8,
            machine_id: None,
            node_type: "hysteria".to_owned(),
            server_port: 8443,
            protocol_settings: json!({
                "version": 2,
                "bandwidth": {"up": "100", "down": 80},
                "obfs": {"open": true, "type": "salamander", "password": "secret"},
                "tls": {"server_name": "edge.example", "allow_insecure": true}
            }),
            custom_outbounds: Value::Null,
            custom_routes: Value::Null,
            cert_config: Value::Null,
            group_ids: Value::Array(Vec::new()),
            logical_id: 8,
            enabled: true,
        };
        let value = node_config(&fields, 10, 20);
        assert_eq!(value["protocol"], "hysteria2");
        assert_eq!(value["tls"], 1);
        assert_eq!(value["server_name"], "edge.example");
        assert!(value.get("tls_settings").is_none());
        assert_eq!(value["obfs"], "salamander");
        assert_eq!(value["obfs-password"], "secret");
        assert_eq!(value["up_mbps"], 100);
        assert_eq!(value["down_mbps"], 80);
        assert!(value["obfs"].is_string());
        assert!(value["tls"].is_number());
    }

    #[test]
    fn config_maps_reality_settings_to_typed_tls_settings() {
        let fields = NodeFields {
            id: 9,
            machine_id: None,
            node_type: "anytls".to_owned(),
            server_port: 9443,
            protocol_settings: json!({
                "reality_settings": {
                    "private_key": "key",
                    "short_id": ["11"],
                    "dest": "edge.example:443"
                }
            }),
            custom_outbounds: Value::Null,
            custom_routes: Value::Null,
            cert_config: Value::Null,
            group_ids: Value::Array(Vec::new()),
            logical_id: 9,
            enabled: true,
        };
        let value = node_config(&fields, 10, 20);
        assert_eq!(value["tls"], 2);
        assert_eq!(value["tls_settings"]["private_key"], "key");
        assert_eq!(value["tls_settings"]["dest"], "edge.example:443");
        assert!(value.get("reality_settings").is_none());
    }

    #[test]
    fn report_maps_online_and_traffic_without_negative_counters() {
        let report: Report = serde_json::from_value(json!({
            "online": {"10": 2, "11": 1},
            "traffic": {"10": [4, 6]},
            "status": {"cpu": 0.25, "mem": {"total": 100, "used": 40}},
            "metrics": {"node_epoch": 9}
        }))
        .unwrap();
        let heartbeat = heartbeat(&report, 7, 8, Some(9), true, 100).unwrap();
        assert_eq!(heartbeat.online_user_ids, vec![10, 11]);
        assert_eq!(heartbeat.connections, 3);
        assert_eq!(heartbeat.rx_bytes, 4);
        assert_eq!(heartbeat.tx_bytes, 6);
        assert_eq!(heartbeat.cpu_millis, 250);
        assert_eq!(heartbeat.memory_millis, 400);
        assert_eq!(heartbeat.node_epoch, 9);
    }

    #[test]
    fn heartbeat_deduplicates_legacy_device_addresses() {
        let report: Report = serde_json::from_value(json!({
            "alive": {"10": ["198.51.100.1", "198.51.100.1", "198.51.100.2"]},
            "online": {"10": 4, "11": 2}
        }))
        .unwrap();
        let heartbeat = heartbeat(&report, 7, 8, None, true, 100).unwrap();
        assert_eq!(heartbeat.online_user_device_counts.get(&10), Some(&2));
        assert_eq!(heartbeat.online_user_device_counts.get(&11), Some(&2));
    }

    #[test]
    fn negative_report_counter_is_rejected() {
        let report: Report = serde_json::from_value(json!({"traffic": {"10": [-1, 0]}})).unwrap();
        assert_eq!(
            traffic_records(&report).unwrap_err(),
            "report_counter_must_be_non_negative"
        );
    }

    #[test]
    fn legacy_uniproxy_maps_are_flattened_around_auth_fields() {
        let traffic: LegacyTraffic = serde_json::from_value(json!({
            "token": "machine-token",
            "node_id": 7,
            "100": [12, 34]
        }))
        .unwrap();
        assert_eq!(traffic.auth.token.as_deref(), Some("machine-token"));
        assert_eq!(traffic.auth.node_id, Some(7));
        assert_eq!(traffic_records_from_map(&traffic.traffic).unwrap().len(), 1);

        let alive: LegacyAlive = serde_json::from_value(json!({
            "token": "machine-token",
            "node_id": 7,
            "100": ["198.51.100.10"]
        }))
        .unwrap();
        assert_eq!(alive.auth.node_id, Some(7));
        assert_eq!(alive.alive["100"], vec!["198.51.100.10"]);
    }
}
