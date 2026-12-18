//! S.M.A.R.T. disk health — Beszel adoption item 2.
//!
//! STATUS: UNVERIFIED DRAFT — written 2026-12-07 without access to the Studio.
//! It was NOT compiled, NOT run, and NOT tested against the real tree.
//! The applying agent must: (1) run the probe commands in SURVEY.md §2 on the
//! Studio first; (2) drop this file at `crates/pulse-app/src/disk_health.rs`;
//! (3) wire it per INTEGRATION.md; (4) `cargo test -p pulse-app` and
//! `cargo build --release --workspace` before claiming anything passes.
//!
//! Design (Beszel as spec only — Beszel is MIT, Copyright (c) 2024 henrygd;
//! this is a reimplementation of its field mapping, not copied code):
//!   - Beszel shells out to smartctl (GPL-family). Pulse MUST NOT bundle
//!     smartctl and MUST NOT shell out to it. The native macOS route is
//!     `diskutil info <disk>` ("SMART Status: Verified | Failing |
//!     Not Supported"), which queries the I/O Kit storage family directly.
//!   - Beszel's per-disk fields map as follows:
//!       smart_status.passed / NVMe CriticalWarning==0  -> DiskStatus::Verified
//!       smartctl temperature / PercentageUsed / MediaErrors / PowerOnHours
//!       -> NOT exposed by any native macOS route (diskutil and
//!       system_profiler report only the one-word status). They are `None`
//!       here by design — Pulse's honest-nulls convention (Phase 1: a
//!       counter that cannot be read reports null, never a fabricated 0).
//!       Do NOT substitute SoC die temperatures from IOHID; they are not
//!       disk temperatures.
//!   - A disk with no "SMART Status:" line (typical: external USB enclosures,
//!     some RAID) is `Unknown`, never "healthy". Unknown never alerts.
//!   - Collection cadence: hourly, matching Beszel's SMART_INTERVAL default
//!     (1h). In Pulse this is enforced by the caller (see INTEGRATION.md):
//!     collect on the item-1 maintenance tick only when >= 60 min have
//!     elapsed since the last collection, plus on demand.
//!   - Fail-soft per disk: one disk's failure never aborts the run.
//!   - Alert: only on a transition INTO Failing (see `should_alert`).
//!     Delivery goes through the EXISTING alert engine (10-min cooldown,
//!     UNUserNotificationCenter shim, lazy auth) — this module only decides
//!     and formats. Pulse has NO quiet-hours mechanism (that is Beszel
//!     item 4, future work); none is built here.

use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Overall S.M.A.R.T. verdict for one physical disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiskStatus {
    /// Drive self-check raises no alarm (`SMART Status: Verified`).
    Verified,
    /// Drive reports failure (`SMART Status: Failing`). Back up immediately.
    Failing,
    /// No S.M.A.R.T. report from this drive (`Not Supported`, or no status
    /// line at all). Says nothing about its health — never treat as healthy.
    Unknown,
}

impl DiskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiskStatus::Verified => "verified",
            DiskStatus::Failing => "failing",
            DiskStatus::Unknown => "unknown",
        }
    }

    /// Map a raw `diskutil info` SMART Status value to a `DiskStatus`.
    /// Case-insensitive; anything unrecognised (including a missing value)
    /// is `Unknown`, never `Verified`.
    #[allow(dead_code)]
    pub fn from_diskutil_value(raw: Option<&str>) -> DiskStatus {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("verified") => DiskStatus::Verified,
            Some("failing") => DiskStatus::Failing,
            _ => DiskStatus::Unknown,
        }
    }
}

/// One physical disk's health snapshot. Temperature and wear are `None`
/// unless a native route exposes them (none does on macOS today — see
/// module docs). Serialise with serde for the Tauri command / history store.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DiskHealth {
    /// `/dev/diskN` identifier, e.g. "disk0".
    pub device: String,
    /// Media name from `diskutil info` ("Device / Media Name"), if any.
    pub media_name: Option<String>,
    /// Transport, e.g. "PCI-Express" / "USB" ("Protocol" line), if any.
    pub protocol: Option<String>,
    /// `Solid State: Yes` line, if present.
    pub solid_state: Option<bool>,
    /// Overall S.M.A.R.T. verdict.
    pub status: DiskStatus,
    /// Disk temperature in Celsius — always `None` via the native route.
    pub temperature_c: Option<f64>,
    /// NVMe "Percentage Used" wear — always `None` via the native route.
    pub wear_percent_used: Option<f64>,
    /// Unix epoch seconds when this snapshot was taken.
    pub checked_at: u64,
}

impl DiskHealth {
    #[allow(dead_code)]
    pub fn unknown(device: &str, checked_at: u64) -> DiskHealth {
        DiskHealth {
            device: device.to_string(),
            media_name: None,
            protocol: None,
            solid_state: None,
            status: DiskStatus::Unknown,
            temperature_c: None,
            wear_percent_used: None,
            checked_at,
        }
    }
}

/// Parse the `KEY: VALUE` lines of `diskutil info` output into a map.
/// Lines without a colon are ignored; keys are matched case-insensitively
/// by the caller through `get_ci`.
#[allow(dead_code)]
pub fn parse_diskutil_info_fields(output: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in output.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            if !key.is_empty() {
                map.insert(key, v.trim().to_string());
            }
        }
    }
    map
}

#[allow(dead_code)]
fn get_ci<'a>(fields: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    fields.get(&key.to_ascii_lowercase()).map(String::as_str)
}

/// Build a `DiskHealth` from one `diskutil info <disk>` text dump.
/// Pure function — unit-tested below without touching any disk.
#[allow(dead_code)]
pub fn parse_diskutil_info(device: &str, output: &str, checked_at: u64) -> DiskHealth {
    let fields = parse_diskutil_info_fields(output);
    let status = DiskStatus::from_diskutil_value(get_ci(&fields, "SMART Status"));
    let solid_state = get_ci(&fields, "Solid State").map(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "yes" | "true")
    });
    DiskHealth {
        device: device.to_string(),
        media_name: get_ci(&fields, "Device / Media Name").map(str::to_string),
        protocol: get_ci(&fields, "Protocol").map(str::to_string),
        solid_state,
        status,
        temperature_c: None,
        wear_percent_used: None,
        checked_at,
    }
}

/// Parse `diskutil list` text output into whole-disk identifiers
/// (`/dev/disk0 (internal, physical):` -> "disk0"). APFS containers,
/// volumes and synthesized disks are NOT returned — only physical disks
/// carry a S.M.A.R.T. status. Pure function, unit-tested below.
#[allow(dead_code)]
pub fn parse_diskutil_list(output: &str) -> Vec<String> {
    let mut disks = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("/dev/disk") {
            // Whole-disk lines look like: disk0 (internal, physical):
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !ident.is_empty()
                && line.contains("physical")
                && !line.contains("synthesized")
            {
                disks.push(format!("disk{ident}"));
            }
        }
    }
    disks.dedup();
    disks
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(target_os = "macos")]
fn run_diskutil(args: &[&str], timeout: Duration) -> Option<String> {
    // std::process::Command has no timeout; run diskutil in a thread and
    // join with a deadline so a wedged DiskArbitration lookup cannot hang
    // the watchdog tick. Matches Beszel's 10 s smartctl timeout.
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = Command::new("diskutil")
            .args(&args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let _ = tx.send(out);
    });
    rx.recv_timeout(timeout).ok().flatten()
}

/// Parse Windows `Get-PhysicalDisk | Select-Object ... | ConvertTo-Json`
/// output (either a single JSON object or an array) into `Vec<DiskHealth>`.
#[allow(dead_code)]
pub fn parse_windows_physical_disks(json_text: &str, checked_at: u64) -> Vec<DiskHealth> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text.trim()) else {
        return Vec::new();
    };
    let items: Vec<&serde_json::Value> = match &val {
        serde_json::Value::Array(arr) => arr.iter().collect(),
        obj @ serde_json::Value::Object(_) => vec![obj],
        _ => Vec::new(),
    };
    items
        .into_iter()
        .map(|item| {
            let dev_id = item
                .get("DeviceId")
                .and_then(|v| v.as_str().map(|s| s.to_string()).or_else(|| v.as_i64().map(|n| n.to_string())))
                .unwrap_or_else(|| "0".to_string());
            let media_name = item
                .get("FriendlyName")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let protocol = item
                .get("BusType")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let solid_state = item.get("MediaType").and_then(|v| v.as_str()).and_then(|s| {
                let u = s.to_ascii_uppercase();
                if u.contains("SSD") {
                    Some(true)
                } else if u.contains("HDD") {
                    Some(false)
                } else {
                    None
                }
            });
            let status = match item
                .get("HealthStatus")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("healthy") => DiskStatus::Verified,
                Some("unhealthy") => DiskStatus::Failing,
                _ => DiskStatus::Unknown,
            };
            DiskHealth {
                device: format!("PhysicalDrive{dev_id}"),
                media_name,
                protocol,
                solid_state,
                status,
                temperature_c: None,
                wear_percent_used: None,
                checked_at,
            }
        })
        .collect()
}

/// Collect health for every physical disk. Fail-soft per disk.
#[cfg(target_os = "macos")]
pub fn collect(timeout_per_call: Duration) -> Vec<DiskHealth> {
    let checked_at = now_unix();
    let list_out = match run_diskutil(&["list"], timeout_per_call) {
        Some(o) => o,
        None => return Vec::new(),
    };
    parse_diskutil_list(&list_out)
        .iter()
        .map(|disk| match run_diskutil(&["info", disk], timeout_per_call) {
            Some(info) => parse_diskutil_info(disk, &info, checked_at),
            None => DiskHealth::unknown(disk, checked_at),
        })
        .collect()
}

#[cfg(target_os = "windows")]
pub fn collect(timeout_per_call: Duration) -> Vec<DiskHealth> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let checked_at = now_unix();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let script = "Get-PhysicalDisk | Select-Object DeviceId,FriendlyName,@{N='BusType';E={$_.BusType.ToString()}},@{N='MediaType';E={$_.MediaType.ToString()}},@{N='HealthStatus';E={$_.HealthStatus.ToString()}} | ConvertTo-Json -Compress";
        let out = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let _ = tx.send(out);
    });
    match rx.recv_timeout(timeout_per_call).ok().flatten() {
        Some(json) => parse_windows_physical_disks(&json, checked_at),
        None => Vec::new(),
    }
}

/// Alert decision: fire only on a transition INTO Failing.
///   - previous Verified/Unknown -> current Failing: alert.
///   - previous Failing -> current Failing: no repeat (the existing alert
///     engine's 10-min cooldown + its own re-fire rules own repeats).
///   - current Verified/Unknown: never alert.
/// The caller passes the previous snapshot for the same device (None on
/// first sight — a disk already Failing at first sight DOES alert, because
/// there is no prior "known failing" state; the cooldown then suppresses
/// repeats).
pub fn should_alert(previous: Option<&DiskHealth>, current: &DiskHealth) -> bool {
    if current.status != DiskStatus::Failing {
        return false;
    }
    match previous {
        None => true,
        Some(prev) => prev.status != DiskStatus::Failing,
    }
}

/// Plain-English alert body, in Pulse's voice (cf. the CPU alert's
/// "CPU has stayed above 50%" title style — the applier should reuse the
/// existing alert engine's title/body call, not invent a new channel).
pub fn alert_summary(health: &DiskHealth) -> String {
    let name = health
        .media_name
        .clone()
        .unwrap_or_else(|| health.device.clone());
    format!(
        "Disk {name} reports S.M.A.R.T. status Failing — back up its data now and replace the drive."
    )
}

/// Persist per-disk snapshots into the item-1 metric history store
/// (`history.db`). Disk health is categorical, not a numeric series, so it
/// gets its own small table alongside the metric rollups rather than being
/// forced into them; rows expire with the store's 30-day window.
/// The caller passes the store's existing connection (see INTEGRATION.md).
/// Idempotent: re-recording the same (device, checked_at) is a no-op.
pub fn record_snapshot(
    conn: &rusqlite::Connection,
    health: &DiskHealth,
) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS disk_health (
            checked_at  INTEGER NOT NULL,
            device      TEXT    NOT NULL,
            status      TEXT    NOT NULL,
            media_name  TEXT,
            protocol    TEXT,
            PRIMARY KEY (device, checked_at)
        );",
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO disk_health
            (checked_at, device, status, media_name, protocol)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            health.checked_at as i64,
            health.device,
            health.status.as_str(),
            health.media_name,
            health.protocol,
        ],
    )?;
    // Windowed expiry matching the store's longest (30-day) tier.
    conn.execute(
        "DELETE FROM disk_health WHERE checked_at < ?1",
        rusqlite::params![health.checked_at as i64 - 30 * 24 * 3600],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO_VERIFIED: &str = "   Device Identifier:        disk0\n   Device Node:              /dev/disk0\n   Whole:                    Yes\n   Part of Whole:            disk0\n   Device / Media Name:      APPLE SSD AP1024Q Media\n   Volume Name:              Not applicable (no file system)\n   Mounted:                  Not applicable (no file system)\n   File System:              None\n   Content (IOContent):      GUID_partition_scheme\n   OS Can Be Installed:      No\n   Media Type:               Generic\n   Protocol:                 PCI-Express\n   SMART Status:             Verified\n   Volume UUID:              00000000-0000-0000-0000-000000000000\n   Disk / Partition UUID:    00000000-0000-0000-0000-000000000000\n   Disk Size:                1.0 TB (1000240963584 Bytes) (exactly 1953525168 512-Byte-Units)\n   Device Block Size:        512 Bytes\n   Read-Only Media:          No\n   Read-Only Volume:         Not applicable (no file system)\n   Device Location:          Internal\n   Removable Media:          Fixed\n   Solid State:              Yes\n   Hardware AES:             Yes\n";

    const INFO_FAILING: &str = "   Device Identifier:        disk2\n   Device / Media Name:      External USB3 HDD Media\n   Protocol:                 USB\n   SMART Status:             Failing\n   Solid State:              No\n";

    const INFO_NOT_SUPPORTED: &str = "   Device Identifier:        disk4\n   Device / Media Name:      USB Flash Media\n   Protocol:                 USB\n   SMART Status:             Not Supported\n   Solid State:              No\n";

    const INFO_NO_SMART_LINE: &str = "   Device Identifier:        disk5\n   Device / Media Name:      Some Enclosure Media\n   Protocol:                 USB\n   Solid State:              No\n";

    const LIST_OUTPUT: &str = "/dev/disk0 (internal, physical):\n   #:                       TYPE NAME                    SIZE       IDENTIFIER\n   0:      GUID_partition_scheme                        *1.0 TB     disk0\n   1:                        EFI EFI                     314.6 MB   disk0s1\n/dev/disk2 (external, physical):\n   #:                       TYPE NAME                    SIZE       IDENTIFIER\n   0:      GUID_partition_scheme                        *2.0 TB     disk2\n/dev/disk3 (synthesized):\n   #:                       TYPE NAME                    SIZE       IDENTIFIER\n   0:      APFS Container Scheme -                      +1.0 TB     disk3\n";

    #[test]
    fn parses_verified_internal_ssd() {
        let h = parse_diskutil_info("disk0", INFO_VERIFIED, 1_700_000_000);
        assert_eq!(h.status, DiskStatus::Verified);
        assert_eq!(h.media_name.as_deref(), Some("APPLE SSD AP1024Q Media"));
        assert_eq!(h.protocol.as_deref(), Some("PCI-Express"));
        assert_eq!(h.solid_state, Some(true));
        assert_eq!(h.temperature_c, None, "native route exposes no temperature");
        assert_eq!(h.wear_percent_used, None, "native route exposes no wear");
    }

    #[test]
    fn parses_failing_disk() {
        let h = parse_diskutil_info("disk2", INFO_FAILING, 1_700_000_000);
        assert_eq!(h.status, DiskStatus::Failing);
        assert_eq!(h.solid_state, Some(false));
    }

    #[test]
    fn not_supported_maps_to_unknown_not_healthy() {
        let h = parse_diskutil_info("disk4", INFO_NOT_SUPPORTED, 1_700_000_000);
        assert_eq!(h.status, DiskStatus::Unknown);
    }

    #[test]
    fn missing_smart_line_maps_to_unknown() {
        let h = parse_diskutil_info("disk5", INFO_NO_SMART_LINE, 1_700_000_000);
        assert_eq!(h.status, DiskStatus::Unknown);
        assert!(!should_alert(None, &h), "unknown must never alert");
    }

    #[test]
    fn status_mapping_is_case_insensitive_and_strict() {
        assert_eq!(
            DiskStatus::from_diskutil_value(Some("verified")),
            DiskStatus::Verified
        );
        assert_eq!(
            DiskStatus::from_diskutil_value(Some("  FAILING  ")),
            DiskStatus::Failing
        );
        assert_eq!(
            DiskStatus::from_diskutil_value(Some("garbage")),
            DiskStatus::Unknown
        );
        assert_eq!(DiskStatus::from_diskutil_value(None), DiskStatus::Unknown);
    }

    #[test]
    fn list_parser_returns_physical_disks_only() {
        assert_eq!(parse_diskutil_list(LIST_OUTPUT), vec!["disk0", "disk2"]);
    }

    #[test]
    fn failing_transition_alerts_once() {
        let failing = parse_diskutil_info("disk2", INFO_FAILING, 1_700_000_000);
        let verified = parse_diskutil_info("disk0", INFO_VERIFIED, 1_700_000_000);
        // First sight of a failing disk alerts (no prior known-failing state).
        assert!(should_alert(None, &failing));
        // Verified -> Failing alerts.
        assert!(should_alert(Some(&verified), &failing));
        // Failing -> Failing does not repeat (cooldown owns repeats).
        assert!(!should_alert(Some(&failing), &failing));
        // Verified never alerts, even after a failing disk.
        assert!(!should_alert(Some(&failing), &verified));
        // Unknown never alerts.
        let unknown = parse_diskutil_info("disk4", INFO_NOT_SUPPORTED, 1_700_000_000);
        assert!(!should_alert(Some(&verified), &unknown));
        assert!(!should_alert(None, &unknown));
    }

    #[test]
    fn alert_summary_names_the_disk() {
        let failing = parse_diskutil_info("disk2", INFO_FAILING, 1_700_000_000);
        let s = alert_summary(&failing);
        assert!(s.contains("External USB3 HDD Media"));
        assert!(s.contains("Failing"));
        assert!(s.contains("back up"));
    }

    #[test]
    fn repeat_recording_is_idempotent() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let h = parse_diskutil_info("disk0", INFO_VERIFIED, 1_700_000_000);
        record_snapshot(&conn, &h).unwrap();
        record_snapshot(&conn, &h).unwrap(); // second run: no duplicate
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM disk_health WHERE device = 'disk0'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        // Old rows expire with the 30-day window: record a 31-day-old row
        // first, then a fresh row — the fresh write's expiry must drop it.
        let old = parse_diskutil_info("disk0", INFO_VERIFIED, 1_700_000_000 - 31 * 24 * 3600);
        record_snapshot(&conn, &old).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM disk_health", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2, "old row present until a newer write expires it");
        record_snapshot(&conn, &h).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM disk_health", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "the 31-day-old row must have expired on the fresh write");
    }

    #[test]
    fn parses_windows_physical_disks_json() {
        let single = r#"{"DeviceId":"0","FriendlyName":"Samsung SSD 990 PRO 2TB","BusType":"NVMe","MediaType":"SSD","HealthStatus":"Healthy"}"#;
        let res = parse_windows_physical_disks(single, 1_700_000_000);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].device, "PhysicalDrive0");
        assert_eq!(res[0].status, DiskStatus::Verified);
        assert_eq!(res[0].solid_state, Some(true));
        assert_eq!(res[0].protocol.as_deref(), Some("NVMe"));

        let multi = r#"[{"DeviceId":"0","FriendlyName":"NVMe","BusType":"NVMe","MediaType":"SSD","HealthStatus":"Healthy"},{"DeviceId":"1","FriendlyName":"Old HDD","BusType":"SATA","MediaType":"HDD","HealthStatus":"Unhealthy"}]"#;
        let res2 = parse_windows_physical_disks(multi, 1_700_000_000);
        assert_eq!(res2.len(), 2);
        assert_eq!(res2[1].status, DiskStatus::Failing);
        assert_eq!(res2[1].solid_state, Some(false));
    }
}
