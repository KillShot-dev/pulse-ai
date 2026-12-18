//! Settings + change journal.
//!
//! Settings storage mirrors the Swift build exactly: the same
//! UserDefaults keys, read and written through CFPreferences with
//! kCFPreferencesCurrentApplication — which, for a binary running
//! under the com.metaphasicgroup.pulseai bundle id, IS the Swift
//! build's defaults domain. A value set in either build is the value
//! the other build reads.
//!   samplingInterval    Double  default 1.0   (Settings: 1 / 2 / 5 s)
//!   cpuAlertThreshold   Double  default 0.9   (fraction of total CPU)
//!   pressureAlertEnabled Bool   default true
//!   appearanceMode      String  default "system" (system/light/dark)
//!   liveDockIcon        Bool    default false
//!
//! The change journal ports Services/ChangeJournal.swift: every
//! journaled change records action + detail + the before/after
//! needed to undo it; undo applies only while the live value still
//! equals the recorded "after" (it never clobbers a later change),
//! and a successful undo records its own entry. Stored as JSON at
//! Application Support/PulseAI/journal.json, newest first, cap 100.
//!
//! One deliberate storage deviation, disclosed in the Phase 5
//! report: the Fleet instance id lives in its own file
//! (fleet-instance-id.txt in the same directory), NOT in the shared
//! defaults key "fleetInstanceID". The two builds coexist on this
//! machine during the transition; sharing one id would make each
//! build mistake the other for itself and suppress exactly the
//! loopback discovery the Fleet view exists to show. The wire
//! protocol is unchanged.

#[cfg(target_os = "macos")]
use pulse_telemetry::{cf_release, cf_to_string, cfstr, CfType};
#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::path::PathBuf;

pub const KEY_SAMPLING: &str = "samplingInterval";
pub const KEY_CPU_THRESHOLD: &str = "cpuAlertThreshold";
pub const KEY_PRESSURE: &str = "pressureAlertEnabled";
pub const KEY_APPEARANCE: &str = "appearanceMode";
pub const KEY_DOCK: &str = "liveDockIcon";

#[cfg(target_os = "macos")]
mod pref_backend {
    use super::*;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFPreferencesCopyAppValue(key: CfType, application_id: CfType) -> CfType;
    fn CFPreferencesSetAppValue(key: CfType, value: CfType, application_id: CfType);
    fn CFPreferencesAppSynchronize(application_id: CfType) -> u8;
    fn CFNumberCreate(allocator: CfType, ty: isize, value: *const c_void) -> CfType;
    fn CFNumberGetValue(number: CfType, ty: isize, value: *mut c_void) -> u8;
    fn CFBooleanGetValue(boolean: CfType) -> u8;
    fn CFGetTypeID(value: CfType) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    static kCFPreferencesCurrentApplication: CfType;
    static kCFBooleanTrue: CfType;
    static kCFBooleanFalse: CfType;
}

const K_CF_NUMBER_DOUBLE: isize = 13; // kCFNumberDoubleType

fn app_id() -> CfType {
    unsafe { kCFPreferencesCurrentApplication }
}

fn pref_copy(key: &str) -> Option<CfType> {
    unsafe {
        let k = cfstr(key);
        let v = CFPreferencesCopyAppValue(k, app_id());
        cf_release(k);
        if v.is_null() {
            None
        } else {
            Some(v)
        }
    }
}

pub fn pref_set_number(key: &str, value: f64) {
    unsafe {
        let k = cfstr(key);
        let n = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_DOUBLE,
            &value as *const f64 as *const c_void,
        );
        CFPreferencesSetAppValue(k, n, app_id());
        CFPreferencesAppSynchronize(app_id());
        cf_release(n);
        cf_release(k);
    }
}

pub fn pref_set_bool(key: &str, value: bool) {
    unsafe {
        let k = cfstr(key);
        let v = if value { kCFBooleanTrue } else { kCFBooleanFalse };
        CFPreferencesSetAppValue(k, v, app_id());
        CFPreferencesAppSynchronize(app_id());
        cf_release(k);
    }
}

pub fn pref_set_string(key: &str, value: &str) {
    unsafe {
        let k = cfstr(key);
        let v = cfstr(value);
        CFPreferencesSetAppValue(k, v, app_id());
        CFPreferencesAppSynchronize(app_id());
        cf_release(v);
        cf_release(k);
    }
}

pub fn pref_number(key: &str) -> Option<f64> {
    let v = pref_copy(key)?;
    unsafe {
        let out = if CFGetTypeID(v) == CFNumberGetTypeID() {
            let mut d: f64 = 0.0;
            if CFNumberGetValue(v, K_CF_NUMBER_DOUBLE, &mut d as *mut f64 as *mut c_void) != 0 {
                Some(d)
            } else {
                None
            }
        } else {
            None
        };
        cf_release(v);
        out
    }
}

pub fn pref_bool(key: &str) -> Option<bool> {
    let v = pref_copy(key)?;
    unsafe {
        let out = if CFGetTypeID(v) == CFBooleanGetTypeID() {
            Some(CFBooleanGetValue(v) != 0)
        } else {
            None
        };
        cf_release(v);
        out
    }
}

pub fn pref_string(key: &str) -> Option<String> {
    let v = pref_copy(key)?;
    let s = cf_to_string(v);
    cf_release(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}
} // mod pref_backend

#[cfg(target_os = "windows")]
mod pref_backend {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn store_path() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join("PulseAI").join("settings.json")
    }

    fn read_map() -> BTreeMap<String, serde_json::Value> {
        std::fs::read_to_string(store_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn write_map(map: &BTreeMap<String, serde_json::Value>) {
        let path = store_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(s) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(path, s);
        }
    }

    pub fn pref_set_number(key: &str, value: f64) {
        let mut m = read_map();
        m.insert(key.to_string(), serde_json::json!(value));
        write_map(&m);
    }

    pub fn pref_set_bool(key: &str, value: bool) {
        let mut m = read_map();
        m.insert(key.to_string(), serde_json::json!(value));
        write_map(&m);
    }

    pub fn pref_set_string(key: &str, value: &str) {
        let mut m = read_map();
        m.insert(key.to_string(), serde_json::json!(value));
        write_map(&m);
    }

    pub fn pref_number(key: &str) -> Option<f64> {
        read_map().get(key).and_then(|v| v.as_f64())
    }

    pub fn pref_bool(key: &str) -> Option<bool> {
        read_map().get(key).and_then(|v| v.as_bool())
    }

    pub fn pref_string(key: &str) -> Option<String> {
        read_map()
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }
}

use pref_backend::{
    pref_bool, pref_number, pref_set_bool, pref_set_number, pref_set_string, pref_string,
};

#[derive(Debug, Clone)]
pub struct Settings {
    pub sampling_interval: f64,
    pub cpu_alert_threshold: f64,
    pub pressure_alert_enabled: bool,
    pub appearance_mode: String,
    pub live_dock_icon: bool,
}

impl Settings {
    pub fn load() -> Settings {
        Settings {
            sampling_interval: pref_number(KEY_SAMPLING).unwrap_or(1.0),
            cpu_alert_threshold: pref_number(KEY_CPU_THRESHOLD).unwrap_or(0.9),
            pressure_alert_enabled: pref_bool(KEY_PRESSURE).unwrap_or(true),
            appearance_mode: pref_string(KEY_APPEARANCE).unwrap_or_else(|| "system".to_string()),
            live_dock_icon: pref_bool(KEY_DOCK).unwrap_or(true),
        }
    }

    pub fn set_sampling_interval(&mut self, v: f64) {
        self.sampling_interval = v;
        pref_set_number(KEY_SAMPLING, v);
    }
    pub fn set_cpu_alert_threshold(&mut self, v: f64) {
        self.cpu_alert_threshold = v;
        pref_set_number(KEY_CPU_THRESHOLD, v);
    }
    pub fn set_pressure_alert_enabled(&mut self, v: bool) {
        self.pressure_alert_enabled = v;
        pref_set_bool(KEY_PRESSURE, v);
    }
    pub fn set_appearance_mode(&mut self, v: &str) {
        self.appearance_mode = v.to_string();
        pref_set_string(KEY_APPEARANCE, v);
    }
    pub fn set_live_dock_icon(&mut self, v: bool) {
        self.live_dock_icon = v;
        pref_set_bool(KEY_DOCK, v);
    }

    /// The live value of a journaled key in the string form the
    /// journal stores (Swift: currentValue(forKey:) — strings as-is,
    /// Doubles via String(Double)).
    pub fn current_value_string(key: &str) -> Option<String> {
        match key {
            KEY_APPEARANCE => pref_string(key),
            KEY_SAMPLING | KEY_CPU_THRESHOLD => pref_number(key).map(|d| swift_double_string(d)),
            _ => pref_string(key).or_else(|| pref_number(key).map(|d| swift_double_string(d))),
        }
    }

    /// Apply a journal "before" string back to its key.
    pub fn set_value_string(&mut self, key: &str, value: &str) {
        match key {
            KEY_APPEARANCE => self.set_appearance_mode(value),
            KEY_SAMPLING => {
                if let Ok(d) = value.parse::<f64>() {
                    self.set_sampling_interval(d);
                }
            }
            KEY_CPU_THRESHOLD => {
                if let Ok(d) = value.parse::<f64>() {
                    self.set_cpu_alert_threshold(d);
                }
            }
            _ => pref_set_string(key, value),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "sampling_interval": self.sampling_interval,
            "cpu_alert_threshold": self.cpu_alert_threshold,
            "pressure_alert_enabled": self.pressure_alert_enabled,
            "appearance_mode": self.appearance_mode,
            "live_dock_icon": self.live_dock_icon,
        })
        .to_string()
    }
}

/// Format like Swift's String(Double) for the values the journal
/// holds: 1.0 -> "1.0", 0.9 -> "0.9", 0.55 -> "0.55".
pub fn swift_double_string(d: f64) -> String {
    if d == d.trunc() && d.abs() < 1e15 {
        format!("{:.1}", d)
    } else {
        format!("{}", d)
    }
}

// ---------------------------------------------------------------------------
// Fleet instance id (own file — see the module header for why)
// ---------------------------------------------------------------------------

pub fn fleet_instance_id(dir: &PathBuf) -> String {
    let path = dir.join("fleet-instance-id.txt");
    if let Ok(s) = std::fs::read_to_string(&path) {
        let t = s.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }
    let id = new_uuid();
    let _ = std::fs::write(&path, &id);
    id
}

pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    #[cfg(unix)]
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut b);
    }
    #[cfg(target_os = "windows")]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                h_algorithm: isize,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        unsafe {
            let _ = BCryptGenRandom(0, b.as_mut_ptr(), b.len() as u32, 0x00000002);
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

// ---------------------------------------------------------------------------
// Change journal (port of ChangeJournal.swift)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JournalEntry {
    pub id: String,
    pub timestamp: f64, // epoch seconds
    pub action: String,
    pub detail: String,
    #[serde(default, rename = "undoKey")]
    pub undo_key: Option<String>,
    #[serde(default, rename = "undoBefore")]
    pub undo_before: Option<String>,
    #[serde(default, rename = "undoAfter")]
    pub undo_after: Option<String>,
    #[serde(default)]
    pub undone: bool,
}

pub struct Journal {
    pub entries: Vec<JournalEntry>, // newest first
    path: PathBuf,
}

impl Journal {
    pub fn load(dir: &PathBuf) -> Journal {
        let path = dir.join("journal.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<JournalEntry>>(&s).ok())
            .unwrap_or_default();
        Journal { entries, path }
    }

    fn save(&self) {
        if let Ok(s) = serde_json::to_string(&self.entries) {
            let _ = std::fs::write(&self.path, s);
        }
    }

    pub fn record(
        &mut self,
        action: &str,
        detail: &str,
        undo_key: Option<&str>,
        undo_before: Option<&str>,
        undo_after: Option<&str>,
    ) {
        self.entries.insert(
            0,
            JournalEntry {
                id: new_uuid(),
                timestamp: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0),
                action: action.to_string(),
                detail: detail.to_string(),
                undo_key: undo_key.map(|s| s.to_string()),
                undo_before: undo_before.map(|s| s.to_string()),
                undo_after: undo_after.map(|s| s.to_string()),
                undone: false,
            },
        );
        if self.entries.len() > 100 {
            self.entries.truncate(100);
        }
        self.save();
    }

    pub fn can_undo(&self, entry: &JournalEntry) -> bool {
        if entry.undone {
            return false;
        }
        match (&entry.undo_key, &entry.undo_before, &entry.undo_after) {
            (Some(key), Some(_), Some(after)) => {
                Settings::current_value_string(key).as_deref() == Some(after.as_str())
            }
            _ => false,
        }
    }

    /// Applies the undo if still safe; returns the plain-language
    /// note for the UI either way (Swift's strings).
    pub fn undo(&mut self, id: &str, settings: &mut Settings) -> String {
        let Some(idx) = self.entries.iter().position(|e| e.id == id) else {
            return "Entry not found.".to_string();
        };
        let entry = self.entries[idx].clone();
        let (Some(key), Some(before)) = (entry.undo_key.clone(), entry.undo_before.clone()) else {
            return "This change has no undo.".to_string();
        };
        if !self.can_undo(&entry) {
            return "Not undone — the setting was changed again after this entry, so Pulse left it as it is.".to_string();
        }
        settings.set_value_string(&key, &before);
        self.entries[idx].undone = true;
        self.save();
        let action = entry.action.clone();
        let detail = entry.detail.clone();
        self.record(&format!("Undid: {action}"), &detail, None, None, None);
        format!("Undone — {} reverted.", action.to_lowercase())
    }

    pub fn to_json(&self) -> String {
        let items: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "timestamp": e.timestamp,
                    "action": e.action,
                    "detail": e.detail,
                    "undoKey": e.undo_key,
                    "undoBefore": e.undo_before,
                    "undoAfter": e.undo_after,
                    "undone": e.undone,
                    "can_undo": self.can_undo(e),
                })
            })
            .collect();
        serde_json::Value::Array(items).to_string()
    }
}
