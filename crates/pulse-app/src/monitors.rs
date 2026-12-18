//! Monitors: the service layer behind the Swift build's
//! HistoryStore + EventLog + AlertService + InsightEngine.
//!
//! * History — append-only JSONL at Application Support/PulseAI/
//!   history.jsonl, one HistoryEvent per line (keys sorted, ISO-8601
//!   timestamps, exactly the Swift encoder's shape), rotated at
//!   10 MB to history.1.jsonl with a single generation kept. The
//!   Swift engine persists thermal-transition events; pressure and
//!   swap transitions go to the (in-memory) event log. Mirrored.
//! * Alerts — AlertService.swift's rules, verbatim: memory pressure
//!   leaving Normal (toggle-gated, 10 min cooldown, one per
//!   transition); CPU at/above the user's threshold sustained 30 s
//!   (names the hottest process; re-arms only below threshold;
//!   10 min cooldown). Authorization is requested lazily — first
//!   would-be fire or an alert-settings change — never at launch.
//!   Delivery is UNUserNotificationCenter via the ObjC shim.
//! * Insights — InsightEngine's rules R1–R5 over the sample ring and
//!   engine statuses, warnings first, capped at four, nothing
//!   manufactured when nothing fires. (Swift has no separate
//!   "runaway process" rule in v1.1 — R4 sustained-CPU is the rule
//!   that covers the territory; the word appears only in the
//!   helper's comments and the HistoryEvent kind note.)

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::settings::Settings;

// ---------------------------------------------------------------------------
// Enriched samples: daemon JSON + the app-side sysctls Swift's
// SystemMetrics reads (pressure, swap) + NSProcessInfo thermal.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct EnrichedSample {
    pub ts: f64,
    pub cpu_util: f64, // percent of total capacity
    pub gpu_util: Option<f64>,
    pub gpu_w: Option<f64>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub mem_pressure: i32, // 1 normal, 2 warning, 4 critical
    pub swap_used: u64,
    pub swap_total: u64,
    pub thermal: i64, // 0 nominal, 1 fair, 2 serious, 3 critical
    pub temp_max: Option<f64>,
}

impl EnrichedSample {
    pub fn cpu_fraction(&self) -> f64 {
        self.cpu_util / 100.0
    }
    pub fn mem_free_fraction(&self) -> f64 {
        if self.mem_total == 0 {
            0.0
        } else {
            1.0 - self.mem_used as f64 / self.mem_total as f64
        }
    }
}

pub fn pressure_label(level: i32) -> &'static str {
    match level {
        2 => "Warning",
        4 => "Critical",
        _ => "Normal",
    }
}

pub fn thermal_label(level: i64) -> &'static str {
    match level {
        1 => "Fair",
        2 => "Serious",
        3 => "Critical",
        _ => "Nominal",
    }
}

/// Resolve a sysctl name to its MIB once and cache it. The
/// enrichment path runs per sample; resolving the name on every
/// call (sysctlbyname) repeats a string-to-MIB lookup the kernel
/// interface lets us do a single time (Neon 038 R61, sysctl half).
/// An empty Vec marks a failed resolution — callers then fall back
/// to sysctlbyname, preserving the original behaviour exactly.
#[cfg(target_os = "macos")]
fn mib_for(name: &str) -> &'static [i32] {
    use std::sync::OnceLock;
    static PRESSURE_MIB: OnceLock<Vec<i32>> = OnceLock::new();
    static SWAP_MIB: OnceLock<Vec<i32>> = OnceLock::new();
    let cell = match name {
        "kern.memorystatus_vm_pressure_level" => &PRESSURE_MIB,
        _ => &SWAP_MIB,
    };
    cell.get_or_init(|| {
        let Ok(cname) = std::ffi::CString::new(name) else {
            return Vec::new();
        };
        let mut mib = vec![0i32; 8];
        let mut len = mib.len();
        let rc = unsafe { libc::sysctlnametomib(cname.as_ptr(), mib.as_mut_ptr(), &mut len) };
        if rc != 0 || len == 0 {
            return Vec::new();
        }
        mib.truncate(len);
        mib
    })
}

/// sysctl read by cached MIB when the name resolved, else by name.
#[cfg(target_os = "macos")]
fn sysctl_read(name: &str, out: *mut libc::c_void, size: &mut usize) -> i32 {
    let mib = mib_for(name);
    if !mib.is_empty() {
        return unsafe {
            libc::sysctl(
                mib.as_ptr() as *mut i32,
                mib.len() as u32,
                out,
                size,
                std::ptr::null_mut(),
                0,
            )
        };
    }
    let cname = match name {
        "kern.memorystatus_vm_pressure_level" => c"kern.memorystatus_vm_pressure_level".as_ptr(),
        _ => c"vm.swapusage".as_ptr(),
    };
    unsafe { libc::sysctlbyname(cname, out, size, std::ptr::null_mut(), 0) }
}

/// kern.memorystatus_vm_pressure_level, with Swift's free-fraction
/// fallback when the sysctl is unavailable.
#[cfg(target_os = "macos")]
pub fn read_pressure(mem_free_fraction: f64) -> i32 {
    let mut level: i32 = 0;
    let mut size = std::mem::size_of::<i32>();
    let rc = sysctl_read(
        "kern.memorystatus_vm_pressure_level",
        &mut level as *mut i32 as *mut libc::c_void,
        &mut size,
    );
    if rc == 0 && (level == 1 || level == 2 || level == 4) {
        return level;
    }
    if mem_free_fraction < 0.05 {
        4
    } else if mem_free_fraction < 0.12 {
        2
    } else {
        1
    }
}

#[cfg(not(target_os = "macos"))]
pub fn read_pressure(mem_free_fraction: f64) -> i32 {
    if mem_free_fraction < 0.05 {
        4
    } else if mem_free_fraction < 0.12 {
        2
    } else {
        1
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Default)]
struct XswUsage {
    total: u64,
    avail: u64,
    used: u64,
    pagesize: usize,
    encrypted: i32,
    _pad: i32,
}

#[cfg(target_os = "macos")]
pub fn read_swap() -> (u64, u64) {
    let mut usage = XswUsage::default();
    let mut size = std::mem::size_of::<XswUsage>();
    let rc = sysctl_read(
        "vm.swapusage",
        &mut usage as *mut XswUsage as *mut libc::c_void,
        &mut size,
    );
    if rc == 0 {
        (usage.used, usage.total)
    } else {
        (0, 0)
    }
}

#[cfg(target_os = "windows")]
pub fn read_swap() -> (u64, u64) {
    pulse_telemetry::pagefile_usage()
}

// ---------------------------------------------------------------------------
// Formatting (ports of Theme.swift's Format)
// ---------------------------------------------------------------------------

pub fn fmt_percent(fraction: f64) -> String {
    format!("{:.0}%", fraction * 100.0)
}

pub fn fmt_cpu_percent(value: f64) -> String {
    if value >= 100.0 {
        format!("{:.0}%", value)
    } else {
        format!("{:.1}%", value)
    }
}

pub fn fmt_bytes(value: u64) -> String {
    // ByteCountFormatter .memory style (1024-based units).
    const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    if value < 1024 {
        return format!("{} bytes", value);
    }
    let mut v = value as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else if v.fract() == 0.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else {
        format!("{:.1} {}", v, UNITS[i])
    }
}

/// ISO-8601 UTC ("2026-12-06T18:00:00Z") — Swift's .iso8601 encoder
/// strategy shape. Civil conversion after Howard Hinnant's algorithm.
pub fn iso8601(epoch: f64) -> String {
    let secs = epoch.floor() as i64;
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        yr, mo, d, h, m, s
    )
}

// ---------------------------------------------------------------------------
// History store (port of HistoryStore.swift)
// ---------------------------------------------------------------------------

pub struct HistoryStore {
    dir: PathBuf,
    /// Neon 038 R32: memoized recent_events_json, keyed on the
    /// history file's (length, mtime, limit). The reader previously
    /// re-read and re-parsed the whole file (up to 10 MB) on every
    /// get_history call; appends change the length/mtime, so the
    /// key self-invalidates and no explicit invalidation is needed.
    cache: std::sync::Mutex<Option<(u64, std::time::SystemTime, usize, String)>>,
}

const HISTORY_MAX_BYTES: u64 = 10 * 1024 * 1024;

impl HistoryStore {
    pub fn new(dir: PathBuf) -> HistoryStore {
        HistoryStore { dir, cache: std::sync::Mutex::new(None) }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("history.jsonl")
    }

    pub fn append(&self, kind: &str, summary: &str, value: Option<f64>, ts: f64) {
        // Sorted keys, as Swift's encoder emits: kind, summary,
        // timestamp, value (value omitted when nil). serde_json's
        // default map ordering is alphabetical, which matches.
        let mut obj = serde_json::Map::new();
        obj.insert("kind".into(), serde_json::Value::String(kind.to_string()));
        obj.insert(
            "summary".into(),
            serde_json::Value::String(summary.to_string()),
        );
        obj.insert(
            "timestamp".into(),
            serde_json::Value::String(iso8601(ts)),
        );
        if let Some(v) = value {
            obj.insert(
                "value".into(),
                serde_json::Number::from_f64(v)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        let line = format!("{}\n", serde_json::Value::Object(obj));
        self.rotate_if_needed();
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file())
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn rotate_if_needed(&self) {
        let file = self.file();
        if let Ok(meta) = std::fs::metadata(&file) {
            if meta.len() >= HISTORY_MAX_BYTES {
                let rotated = self.dir.join("history.1.jsonl");
                let _ = std::fs::remove_file(&rotated);
                let _ = std::fs::rename(&file, &rotated);
            }
        }
    }

    /// Newest last, at most `limit` events (Swift: recentEvents).
    pub fn recent_events_json(&self, limit: usize) -> String {
        let key = std::fs::metadata(self.file()).ok().and_then(|m| {
            m.modified().ok().map(|mtime| (m.len(), mtime, limit))
        });
        if let Some((len, mtime, lim)) = key {
            if let Some((cl, cm, clim, json)) = self.cache.lock().unwrap().as_ref() {
                if *cl == len && *cm == mtime && *clim == lim {
                    return json.clone();
                }
            }
        }
        let Ok(text) = std::fs::read_to_string(self.file()) else {
            return "[]".to_string();
        };
        let lines: Vec<&str> = text.lines().collect();
        let tail = &lines[lines.len().saturating_sub(limit)..];
        let values: Vec<serde_json::Value> = tail
            .iter()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .collect();
        let json = serde_json::Value::Array(values).to_string();
        if let Some((len, mtime, lim)) = key {
            *self.cache.lock().unwrap() = Some((len, mtime, lim, json.clone()));
        }
        json
    }
}



// ---------------------------------------------------------------------------
// Event log (port of EventLog — in-memory session events)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub ts: f64,
    pub kind: String,
    pub text: String,
}

#[derive(Default)]
pub struct EventLog {
    pub entries: VecDeque<LogEntry>,
}

impl EventLog {
    pub fn post(&mut self, kind: &str, text: &str, ts: f64) {
        self.entries.push_back(LogEntry {
            ts,
            kind: kind.to_string(),
            text: text.to_string(),
        });
        while self.entries.len() > 200 {
            self.entries.pop_front();
        }
    }

    pub fn to_json(&self) -> String {
        let items: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "timestamp": e.ts,
                    "kind": e.kind,
                    "text": e.text,
                })
            })
            .collect();
        serde_json::Value::Array(items).to_string()
    }
}

// ---------------------------------------------------------------------------
// Alerts (port of AlertService.swift)
// ---------------------------------------------------------------------------

const SUSTAINED_CPU_SECONDS: f64 = 30.0;
const COOLDOWN_SECONDS: f64 = 600.0;

#[derive(Default)]
pub struct AlertEngine {
    cpu_above_since: Option<Instant>,
    cpu_armed: bool,
    last_cpu_alert_at: Option<Instant>,
    last_pressure: i32,
    last_pressure_alert_at: Option<Instant>,
    /// Last disk-failing alert (Beszel item 2) — its own 10-min
    /// cooldown, same as the other rules.
    last_disk_alert_at: Option<Instant>,
    auth_requested: bool,
    /// Every delivery, for the UI + validation: (ts, title, shim rc).
    pub fired: Vec<(f64, String, i64)>,
}

impl AlertEngine {
    pub fn new(initial_pressure: i32) -> AlertEngine {
        AlertEngine {
            cpu_armed: true,
            last_pressure: initial_pressure,
            ..Default::default()
        }
    }

    pub fn alert_settings_changed(&mut self) {
        self.request_authorization();
    }

    fn request_authorization(&mut self) {
        if self.auth_requested {
            return;
        }
        self.auth_requested = true;
        unsafe { crate::shim::pulse_shim_notify_request_auth() };
    }

    fn post(&mut self, title: &str, body: &str, ts: f64, log: &mut EventLog) {
        self.request_authorization();
        let status = unsafe { crate::shim::pulse_shim_notify_auth_status() };
        if status != 2 && status != 3 {
            // Not authorized (or undetermined): Swift silently drops
            // the post in that case too — but record it in the
            // session log so the drop is visible, not silent.
            log.post(
                "alert",
                &format!("Alert not delivered (notification status {status}): {title}"),
                ts,
            );
            self.fired.push((ts, title.to_string(), -100 - status));
            return;
        }
        let rc = crate::shim::notify_post(&format!("Pulse AI — {title}"), body);
        self.fired.push((ts, title.to_string(), rc));
        log.post("alert", &format!("Alert: {title}"), ts);
    }

    /// Evaluate one sample. `top_process` is consulted only when a
    /// CPU alert actually fires (the caller collects it lazily via
    /// the closure).
    pub fn evaluate<F: FnMut() -> Option<(String, f64)>>(
        &mut self,
        sample: &EnrichedSample,
        settings: &Settings,
        mut top_process: F,
        log: &mut EventLog,
    ) {
        // Memory pressure (transition out of Normal only).
        let level = sample.mem_pressure;
        if settings.pressure_alert_enabled
            && self.last_pressure == 1
            && level != 1
            && self
                .last_pressure_alert_at
                .map_or(true, |t| t.elapsed() >= Duration::from_secs_f64(COOLDOWN_SECONDS))
        {
            self.last_pressure_alert_at = Some(Instant::now());
            self.post(
                &format!("Memory pressure is {}", pressure_label(level).to_lowercase()),
                "macOS reports memory pressure has left Normal. Swap and compression are working harder — closing something large will relieve it.",
                sample.ts,
                log,
            );
        }
        self.last_pressure = level;

        // Sustained CPU.
        let threshold = settings.cpu_alert_threshold;
        if sample.cpu_fraction() >= threshold {
            if self.cpu_above_since.is_none() {
                self.cpu_above_since = Some(Instant::now());
            }
            let sustained = self
                .cpu_above_since
                .map_or(false, |t| t.elapsed() >= Duration::from_secs_f64(SUSTAINED_CPU_SECONDS));
            let cooled = self
                .last_cpu_alert_at
                .map_or(true, |t| t.elapsed() >= Duration::from_secs_f64(COOLDOWN_SECONDS));
            if self.cpu_armed && sustained && cooled {
                self.cpu_armed = false;
                self.last_cpu_alert_at = Some(Instant::now());
                let culprit = match top_process() {
                    Some((name, cpu)) => {
                        format!(" Hottest right now: {} at {}.", name, fmt_cpu_percent(cpu))
                    }
                    None => String::new(),
                };
                self.post(
                    &format!("CPU has stayed above {}", fmt_percent(threshold)),
                    &format!(
                        "Sustained for over {} seconds.{}",
                        SUSTAINED_CPU_SECONDS as i64, culprit
                    ),
                    sample.ts,
                    log,
                );
            }
        } else {
            self.cpu_above_since = None;
            self.cpu_armed = true;
        }
    }

    /// Disk-health rule (Beszel item 2): a disk that has
    /// transitioned into Failing. Called from the hourly
    /// disk-health collection, not from the per-sample
    /// evaluate() — the transition decision (should_alert) is
    /// made by the caller; this is the fire path only, with the
    /// same 10-minute cooldown and delivery as the other rules.
    /// `post` logs the drop when notification authorization is
    /// denied, exactly like the CPU/pressure rules.
    pub fn disk_failing(
        &mut self,
        health: &crate::disk_health::DiskHealth,
        ts: f64,
        log: &mut EventLog,
    ) {
        let cooled = self.last_disk_alert_at.map_or(true, |t| {
            t.elapsed() >= Duration::from_secs_f64(COOLDOWN_SECONDS)
        });
        if !cooled {
            return;
        }
        self.last_disk_alert_at = Some(Instant::now());
        self.post(
            "Disk health",
            &crate::disk_health::alert_summary(health),
            ts,
            log,
        );
    }
}

// ---------------------------------------------------------------------------
// Insights (port of Insights.swift, rules R1–R5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Insight {
    pub id: String,
    pub title: String,
    pub window_text: String,
    pub provenance: String, // "Measured" | "Observed"
    pub is_warning: bool,
}

impl Insight {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"id\":\"{}\",\"title\":\"{}\",\"window_text\":\"{}\",\"provenance\":\"{}\",\"is_warning\":{}}}",
            pulse_processes::json_esc(&self.id),
            pulse_processes::json_esc(&self.title),
            pulse_processes::json_esc(&self.window_text),
            self.provenance,
            self.is_warning,
        )
    }
}

/// The engine facts the rules read — a projection of
/// pulse_ai::engines::EngineStatus (kind is the display name).
#[derive(Debug, Clone, Default)]
pub struct EngineFact {
    pub kind: String,
    pub online: bool,
    pub active_generation: bool,
    pub loaded_memory_bytes: u64,
    pub loaded_model_names: Vec<String>,
    pub tps: Option<f64>,
}

fn window_label(since: Instant, now: Instant) -> String {
    let seconds = now.duration_since(since).as_secs_f64();
    if seconds < 90.0 {
        "in the last minute".to_string()
    } else if seconds < 3600.0 {
        format!("for {} min", (seconds / 60.0) as i64)
    } else {
        let hours = seconds / 3600.0;
        if hours < 1.5 {
            "for about an hour".to_string()
        } else {
            format!("for {:.1} h", hours)
        }
    }
}

#[derive(Default)]
pub struct InsightEngine {
    idle_since: HashMap<String, Instant>,
}

impl InsightEngine {
    pub fn evaluate(
        &mut self,
        ring: &VecDeque<EnrichedSample>,
        engines: &[EngineFact],
        top_process: Option<&(String, f64)>,
    ) -> Vec<Insight> {
        let now = Instant::now();
        let mut found: Vec<Insight> = Vec::new();
        let Some(latest) = ring.back() else {
            return found;
        };

        // R1 — swap in use under memory pressure.
        if latest.swap_used > 0 && latest.mem_pressure != 1 {
            found.push(Insight {
                id: "swap-pressure".into(),
                title: format!(
                    "{} of swap is in use — memory pressure is costing speed.",
                    fmt_bytes(latest.swap_used)
                ),
                window_text: "right now".into(),
                provenance: "Measured".into(),
                is_warning: true,
            });
        }

        // R2 — a loaded model held by an engine that has been idle.
        for e in engines.iter().filter(|e| e.online) {
            if e.active_generation {
                self.idle_since.remove(&e.kind);
            } else if e.loaded_memory_bytes >= 1_073_741_824 {
                self.idle_since.entry(e.kind.clone()).or_insert(now);
            } else {
                self.idle_since.remove(&e.kind);
            }
            if let Some(&since) = self.idle_since.get(&e.kind) {
                if now.duration_since(since) >= Duration::from_secs(1800)
                    && e.loaded_memory_bytes >= 1_073_741_824
                {
                    let subject = e
                        .loaded_model_names
                        .first()
                        .cloned()
                        .unwrap_or_else(|| e.kind.clone());
                    let label = window_label(since, now);
                    found.push(Insight {
                        id: format!("idle-model-{}", e.kind),
                        title: format!(
                            "{} has held {} ({}) while idle {} — a loaded model you may have forgotten.",
                            e.kind,
                            fmt_bytes(e.loaded_memory_bytes),
                            subject,
                            label
                        ),
                        window_text: label,
                        provenance: "Observed".into(),
                        is_warning: false,
                    });
                }
            }
        }

        // R3 — thermal pressure while an engine generates.
        if latest.thermal >= 2 {
            if let Some(active) = engines.iter().find(|e| e.active_generation) {
                found.push(Insight {
                    id: "thermal-generating".into(),
                    title: format!(
                        "Thermal pressure is {} while {} is generating — expect throughput to fall.",
                        thermal_label(latest.thermal).to_lowercase(),
                        active.kind
                    ),
                    window_text: "right now".into(),
                    provenance: "Measured".into(),
                    is_warning: true,
                });
            }
        }

        // R4 — sustained CPU over the last stretch of samples.
        if ring.len() >= 120 {
            let window: Vec<&EnrichedSample> = ring.iter().rev().take(240).collect();
            let average =
                window.iter().map(|s| s.cpu_fraction()).sum::<f64>() / window.len() as f64;
            if average > 0.90 {
                if let Some((name, cpu)) = top_process {
                    found.push(Insight {
                        id: "sustained-cpu".into(),
                        title: format!(
                            "CPU has averaged {} over the last {} samples — {} is the largest contributor at {}.",
                            fmt_percent(average),
                            window.len(),
                            name,
                            fmt_cpu_percent(*cpu)
                        ),
                        window_text: format!("last {} samples", window.len()),
                        provenance: "Measured".into(),
                        is_warning: true,
                    });
                }
            }
        }

        // R5 — GPU saturated while generating.
        if let Some(gpu) = latest.gpu_util {
            if gpu >= 98.0 {
                if let Some(active) = engines.iter().find(|e| e.active_generation) {
                    found.push(Insight {
                        id: "gpu-saturated".into(),
                        title: format!(
                            "The GPU is saturated ({}%) while {} generates — the GPU is the bottleneck right now.",
                            (gpu * 10.0).round() / 10.0,
                            active.kind
                        ),
                        window_text: "right now".into(),
                        provenance: "Measured".into(),
                        is_warning: false,
                    });
                }
            }
        }

        // Warnings first, then observations; cap at four.
        found.sort_by_key(|i| if i.is_warning { 0 } else { 1 });
        found.truncate(4);
        found
    }
}
