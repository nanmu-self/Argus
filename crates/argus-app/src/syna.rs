//! Syna desktop display reporter: answers the ESP32 panel's UDP discovery
//! requests with this computer's readings.
//!
//! The panel broadcasts `AI_PANEL_DISCOVER_V1` every few seconds on UDP port
//! 8766 and expects an `AI_PANEL_REPORTER_V1` JSON reply with the performance
//! numbers. Everything the panel shows comes from that reply; its HTTP port
//! is only stored for compatibility. The AI quota fields of the original
//! Reporter are left out on purpose and the panel falls back to its defaults.

use std::time::{SystemTime, UNIX_EPOCH};

use argus_core::Snapshot;
use argus_core::hardware;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Port the panel sends discovery requests to.
pub const DISCOVERY_PORT: u16 = 8766;
/// Discovery request type, both as plain bytes and in the JSON form.
pub const DISCOVERY_REQUEST: &str = "AI_PANEL_DISCOVER_V1";
/// Reply type the panel accepts.
pub const REPORTER_TYPE: &str = "AI_PANEL_REPORTER_V1";
/// Protocol version in the reply.
pub const PROTOCOL_VERSION: u32 = 1;
/// Compatibility value for the panel's `http_port` field.
pub const HTTP_PORT: u16 = 8765;

/// What this computer tells panels about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Identity {
    pub reporter_id: String,
    pub computer_name: String,
    pub pairing_token: String,
}

impl Identity {
    /// A fresh stable identity for this installation.
    pub fn generate() -> Self {
        Self {
            reporter_id: new_uuid(),
            computer_name: computer_name(),
            pairing_token: new_token(),
        }
    }

    /// The hash the panel stores to recognize this Reporter.
    pub fn pairing_hash(&self) -> String {
        let digest = Sha256::digest(self.pairing_token.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Fills in whatever is missing without replacing saved values.
    pub fn complete(&mut self) {
        if self.reporter_id.is_empty() {
            self.reporter_id = new_uuid();
        }
        if self.computer_name.is_empty() {
            self.computer_name = computer_name();
        }
        if self.pairing_token.is_empty() {
            self.pairing_token = new_token();
        }
    }
}

/// The identity the Python Reporter kept in `%LOCALAPPDATA%\AIAgentPanel`,
/// so an upgraded installation keeps a display's existing pairing.
pub fn legacy_identity() -> Option<Identity> {
    let root = std::env::var_os("LOCALAPPDATA")?;
    let path = std::path::PathBuf::from(root)
        .join("AIAgentPanel")
        .join("reporter.json");
    let text = std::fs::read_to_string(path).ok()?;
    identity_from_legacy_json(&text)
}

fn identity_from_legacy_json(text: &str) -> Option<Identity> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let reporter_id = value.get("reporter_id")?.as_str()?.to_owned();
    let pairing_token = value.get("pairing_token")?.as_str()?.to_owned();
    if reporter_id.is_empty() || pairing_token.is_empty() {
        return None;
    }
    Some(Identity {
        reporter_id,
        computer_name: value
            .get("computer_name")
            .and_then(|name| name.as_str())
            .unwrap_or_default()
            .to_owned(),
        pairing_token,
    })
}

/// A parsed discovery request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryRequest {
    pub board_id: String,
}

/// Parses the panel's discovery request, plain or JSON, and ignores anything
/// else on the port.
pub fn parse_request(payload: &[u8]) -> Option<DiscoveryRequest> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text == DISCOVERY_REQUEST {
        return Some(DiscoveryRequest {
            board_id: String::new(),
        });
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if value.get("type")?.as_str()? != DISCOVERY_REQUEST {
        return None;
    }
    Some(DiscoveryRequest {
        board_id: value
            .get("board_id")
            .and_then(|id| id.as_str())
            .unwrap_or_default()
            .chars()
            .take(32)
            .collect(),
    })
}

/// Performance numbers as the panel's `performance` object expects them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Performance {
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub gpu_percent: Option<f64>,
    pub disk_percent: f64,
    pub cpu_temp_c: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub upload_bytes_per_sec: f64,
    pub download_bytes_per_sec: f64,
}

/// Reads the panel's numbers from an Argus snapshot. The five base numbers
/// are always present (the panel drops the whole page otherwise); missing
/// sensors stay `null` and show as `--`.
pub fn performance_from_snapshot(snapshot: &Snapshot) -> Performance {
    let system = &snapshot.system;
    let hardware = &snapshot.hardware;

    let cpu_percent = percent(system.cpu);
    let memory_percent = if system.mem_total > 0 {
        percent(system.mem_used as f32 / system.mem_total as f32 * 100.0)
    } else {
        0.0
    };
    let disk_percent = percent(
        hardware::system_drive_used_percent()
            .or_else(|| {
                hardware
                    .disks
                    .iter()
                    .find_map(|disk| disk.active)
                    .map(|active| active.clamp(0.0, 100.0))
            })
            .unwrap_or(0.0),
    );

    let gpu_percent = hardware
        .gpus
        .iter()
        .map(|gpu| gpu.util)
        .filter(|util| util.is_finite())
        .reduce(f32::max)
        .map(percent);

    let cpu_temp_c = hardware
        .cpu_sensors
        .as_ref()
        .and_then(|sensors| {
            sensors
                .package_celsius
                .or(sensors.control_celsius)
                .or_else(|| {
                    sensors
                        .core_temperatures
                        .iter()
                        .map(|core| core.celsius)
                        .filter(|value| value.is_finite())
                        .reduce(f32::max)
                })
        })
        .filter(|value| value.is_finite() && *value > 0.0 && *value < 150.0)
        .map(|value| round1(value as f64));

    let gpu_temp_c = hardware
        .gpus
        .iter()
        .filter_map(|gpu| gpu.temperature)
        .filter(|value| value.is_finite() && *value > 0.0 && *value < 150.0)
        .reduce(f32::max)
        .map(|value| round1(value as f64));

    let upload_bytes_per_sec = hardware.nics.iter().map(|nic| nic.tx as f64).sum::<f64>();
    let download_bytes_per_sec = hardware.nics.iter().map(|nic| nic.rx as f64).sum::<f64>();

    Performance {
        cpu_percent,
        memory_percent,
        gpu_percent,
        disk_percent,
        cpu_temp_c,
        gpu_temp_c,
        upload_bytes_per_sec: round1(upload_bytes_per_sec),
        download_bytes_per_sec: round1(download_bytes_per_sec),
    }
}

/// Builds the JSON reply for one discovery request.
pub fn response_json(
    identity: &Identity,
    snapshot: Option<&Snapshot>,
    local_ip: Option<&str>,
) -> String {
    let performance = snapshot.map(performance_from_snapshot);
    let performance = match performance {
        Some(performance) => serde_json::to_value(&performance).unwrap_or_default(),
        None => serde_json::json!({
            "cpu_percent": 0.0,
            "memory_percent": 0.0,
            "gpu_percent": null,
            "disk_percent": 0.0,
            "cpu_temp_c": null,
            "gpu_temp_c": null,
            "upload_bytes_per_sec": 0.0,
            "download_bytes_per_sec": 0.0,
        }),
    };
    serde_json::json!({
        "type": REPORTER_TYPE,
        "version": PROTOCOL_VERSION,
        "reporter_id": identity.reporter_id,
        "pairing_hash": identity.pairing_hash(),
        "computer_name": identity.computer_name,
        "agent_state": "IDLE",
        "performance": performance,
        "ip": local_ip.unwrap_or(""),
        "http_port": HTTP_PORT,
    })
    .to_string()
}

/// Answers one UDP payload: `Some((board_id, reply_json))` for a discovery
/// request, `None` for anything else.
pub fn handle_request(
    payload: &[u8],
    identity: &Identity,
    snapshot: Option<&Snapshot>,
    local_ip: Option<&str>,
) -> Option<(String, String)> {
    let request = parse_request(payload)?;
    Some((
        request.board_id,
        response_json(identity, snapshot, local_ip),
    ))
}

/// State the settings page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub listening: bool,
    pub failure: Option<i32>,
    pub last_peer: Option<String>,
    pub last_board: Option<String>,
    pub last_seen_ms: Option<i64>,
    pub requests: u64,
}

fn percent(value: f32) -> f64 {
    if value.is_finite() {
        round1(value.clamp(0.0, 100.0) as f64)
    } else {
        0.0
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "UNKNOWN-PC".to_owned())
}

fn new_uuid() -> String {
    let bytes = random_bytes(16);
    let hex: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex[0..4].concat(),
        hex[4..6].concat(),
        hex[6..8].concat(),
        hex[8..10].concat(),
        hex[10..16].concat()
    )
}

fn new_token() -> String {
    let bytes = random_bytes(18);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Pseudo-random bytes from the clock, process and an address, stretched
/// through SHA-256. The pairing token is a local filter rather than an
/// authentication secret, so no platform RNG is required.
fn random_bytes(length: usize) -> Vec<u8> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let local = 0u8;
    let mut output = Vec::with_capacity(length);
    let mut round = 0u64;
    while output.len() < length {
        let mut hasher = Sha256::new();
        hasher.update(nanos.to_le_bytes());
        hasher.update(std::process::id().to_le_bytes());
        hasher.update((&local as *const u8 as usize as u64).to_le_bytes());
        hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        hasher.update(round.to_le_bytes());
        output.extend_from_slice(&hasher.finalize());
        round += 1;
    }
    output.truncate(length);
    output
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn identity() -> Identity {
        Identity {
            reporter_id: "reporter-1".into(),
            computer_name: "CONTOSO-PC".into(),
            pairing_token: "secret".into(),
        }
    }

    #[test]
    fn discovery_requests_are_recognized_plain_and_as_json() {
        assert_eq!(
            parse_request(DISCOVERY_REQUEST.as_bytes()),
            Some(DiscoveryRequest {
                board_id: String::new()
            })
        );
        let request = br#"{"type":"AI_PANEL_DISCOVER_V1","board_id":"A1B2C3D4E5F6"}"#;
        assert_eq!(
            parse_request(request),
            Some(DiscoveryRequest {
                board_id: "A1B2C3D4E5F6".into()
            })
        );
        assert!(parse_request(b"something else").is_none());
        assert!(parse_request(br#"{"type":"OTHER"}"#).is_none());
    }

    #[test]
    fn reply_has_the_fields_the_panel_requires() {
        let snapshot = Snapshot::default();
        let reply = handle_request(
            br#"{"type":"AI_PANEL_DISCOVER_V1","board_id":"BOARD1"}"#,
            &identity(),
            Some(&snapshot),
            Some("192.168.1.20"),
        )
        .expect("a discovery reply");
        assert_eq!(reply.0, "BOARD1");
        let value: serde_json::Value = serde_json::from_str(&reply.1).unwrap();
        assert_eq!(value["type"], REPORTER_TYPE);
        assert_eq!(value["reporter_id"], "reporter-1");
        assert_eq!(value["computer_name"], "CONTOSO-PC");
        assert_eq!(value["http_port"], HTTP_PORT as f64);
        assert_eq!(value["ip"], "192.168.1.20");
        assert_eq!(value["pairing_hash"].as_str().unwrap().len(), 64);
        assert_eq!(
            value["pairing_hash"],
            "2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b"
        );
        // AI quota fields are intentionally absent; the panel falls back to defaults.
        assert!(value.get("codex_short_remaining").is_none());
        assert!(value.get("quota_provider_title").is_none());
        let performance = &value["performance"];
        for field in [
            "cpu_percent",
            "memory_percent",
            "disk_percent",
            "upload_bytes_per_sec",
            "download_bytes_per_sec",
        ] {
            assert!(performance[field].is_number(), "{field} must be a number");
        }
        assert!(performance["gpu_percent"].is_null());
        assert!(performance["cpu_temp_c"].is_null());
    }

    #[test]
    fn performance_reads_the_snapshot_numbers() {
        let mut snapshot = Snapshot::default();
        snapshot.system.cpu = 42.4;
        snapshot.system.mem_total = 1000;
        snapshot.system.mem_used = 250;
        snapshot.hardware.gpus.push(argus_core::hardware::GpuStats {
            util: 37.6,
            temperature: Some(61.2),
            ..Default::default()
        });
        snapshot.hardware.nics.push(argus_core::hardware::NicStats {
            info: Arc::new(Default::default()),
            rx: 1024,
            tx: 512,
        });
        let performance = performance_from_snapshot(&snapshot);
        assert_eq!(performance.cpu_percent, 42.4);
        assert_eq!(performance.memory_percent, 25.0);
        assert_eq!(performance.gpu_percent, Some(37.6));
        assert_eq!(performance.gpu_temp_c, Some(61.2));
        assert_eq!(performance.upload_bytes_per_sec, 512.0);
        assert_eq!(performance.download_bytes_per_sec, 1024.0);
        assert!(performance.disk_percent >= 0.0 && performance.disk_percent <= 100.0);
    }

    #[test]
    fn the_old_reporter_identity_is_read_for_a_seamless_upgrade() {
        let legacy = identity_from_legacy_json(
            r#"{"reporter_id":"82d31063-460d-4856-84ed-c6266fd7f592","computer_name":"CONTOSO-PC","pairing_token":"JsvL3xcqygQaH_g0UHba8Ulc"}"#,
        )
        .expect("the legacy identity");
        assert_eq!(legacy.reporter_id, "82d31063-460d-4856-84ed-c6266fd7f592");
        assert_eq!(legacy.computer_name, "CONTOSO-PC");
        assert_eq!(legacy.pairing_token, "JsvL3xcqygQaH_g0UHba8Ulc");
        assert_eq!(
            legacy.pairing_hash(),
            "71fcafcec15a7eeddaad600a36973b9f2cb1ee7f948f504339402b4e155ed28d"
        );
        assert!(identity_from_legacy_json(r#"{"reporter_id":"","pairing_token":"x"}"#).is_none());
        assert!(identity_from_legacy_json("not json").is_none());
    }

    #[test]
    fn identity_generation_is_stable_and_complete() {
        let mut identity = Identity::generate();
        let original = identity.clone();
        identity.complete();
        assert_eq!(identity, original);
        assert_eq!(identity.reporter_id.len(), 36);
        assert_eq!(identity.pairing_token.len(), 36);
        assert_eq!(identity.pairing_hash().len(), 64);
    }
}
