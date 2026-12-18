// pulse-app — Pulse AI, Tauri 2 shell over the pulse-core Rust crates.
//
// Production build (Phase 4/5): bundle ID com.metaphasicgroup.pulseai —
// the same identity as the Swift build, staged beside it; cutover
// remains the owner's separate decision.
//
// Backend shape (design §2 + Phase 5 service layer):
//   * a socket thread owns the Unix-socket connection to
//     pulse-telemetryd (spawned here if not already running; the
//     daemon supervises the sampler itself, Phase 1) and forwards
//     each sample to the frontend as a `telemetry` event — enriched
//     app-side with the sysctls Swift's SystemMetrics reads (memory
//     pressure, swap) and the NSProcessInfo thermal level;
//   * typed commands bridge to the Phase 2 crates: pulse-ai (engine
//     polls + model inventory), pulse-processes (snapshots, verdicts,
//     genealogy, termination), pulse-licensing (Ed25519 + keychain);
//   * the Phase 5 services run here, ported from the Swift build:
//     Settings + change journal (CFPreferences — the same defaults
//     domain the Swift build uses), HistoryStore (JSONL, 10 MB
//     rotation), MetricHistory (SQLite, Beszel-style tiered
//     rollups), DiskHealth (S.M.A.R.T. via diskutil, Beszel
//     item 2), AlertService (UNUserNotificationCenter via the
//     shim), InsightEngine (rules R1–R5), FleetDiscovery (Bonjour
//     dns_sd, the Swift TXT protocol), the menu-bar tray, and the
//     live Dock tile (NSDockTile via the shim);
//   * presentation state (visible vs hidden/minimized) drives the
//     daemon cadence — transitions only, reconciled by the frontend
//     signal plus a slow backend watchdog; while hidden, samples are
//     buffered (PushGate) and flushed as one backlog event on
//     restore. The visible cadence is the user's sampling setting.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod disk_health;
mod fleet;
mod metric_history;
mod monitors;
mod settings;
mod shim;
mod startup;
mod system_info;
mod win_icon;

use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};

use metric_history::MetricHistory;
use monitors::{
    AlertEngine, EnrichedSample, EventLog, HistoryStore, InsightEngine,
};
use settings::{Journal, Settings};

// Keychain identity: the production service name, identical to the
// Swift build's (Services/LicenseService.swift), so an activation made
// in either build is honoured by the other.
const KC_SERVICE: &str = "com.metaphasicgroup.pulseai.license";
const KC_ACCOUNT: &str = "activation-serial";

fn home() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        PathBuf::from(
            std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_else(|_| ".".to_string()),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        PathBuf::from(std::env::var("HOME").expect("HOME set"))
    }
}
/// App-owned runtime directory (socket + daemon log + history +
/// journal). Deliberately outside the development tree: the packaged
/// app is self-contained and must not depend on ~/pulse-core existing.
fn runtime_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home());
        base.join("PulseAI")
    }
    #[cfg(not(target_os = "windows"))]
    {
        home().join("Library/Application Support/PulseAI")
    }
}
#[cfg(unix)]
fn sock_path() -> PathBuf {
    runtime_dir().join("pulse-telemetry.sock")
}
#[cfg(unix)]
fn daemon_log_path() -> PathBuf {
    runtime_dir().join("telemetryd.log")
}
/// The telemetry daemon ships inside the bundle at
/// Contents/Resources/helpers/pulse-telemetryd, resolved relative to
/// this executable (Contents/MacOS/pulse-app).
#[cfg(unix)]
fn daemon_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pulse-app"));
    exe.parent() // Contents/MacOS
        .and_then(|macos| macos.parent()) // Contents
        .map(|contents| contents.join("Resources/helpers/pulse-telemetryd"))
        .unwrap_or_else(|| PathBuf::from("pulse-telemetryd"))
}
fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn now_epoch_f() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

struct TrayHandles {
    cpu: MenuItem<tauri::Wry>,
    mem: MenuItem<tauri::Wry>,
    thermal: MenuItem<tauri::Wry>,
    gpu: MenuItem<tauri::Wry>,
    top: MenuItem<tauri::Wry>,
    tps: MenuItem<tauri::Wry>,
}

struct AppState {
    /// Channel to the socket-writer thread (daemon command lines).
    cmd_tx: Mutex<Option<mpsc::Sender<String>>>,
    /// Persistent process collector — cpu_percent is a delta between
    /// successive collect() calls, so it must outlive a single command.
    collector: Mutex<pulse_processes::Collector>,
    /// Native macOS network byte-rate sampler (getifaddrs deltas).
    net_sampler: Mutex<system_info::NetworkSampler>,
    /// The telemetryd child, iff this app instance spawned it (macOS).
    #[cfg(unix)]
    daemon_child: Mutex<Option<Child>>,
    #[cfg(unix)]
    daemon_spawned_by_us: AtomicBool,
    /// Frontend-reported hidden state (document.visibilitychange).
    ui_hidden: AtomicBool,
    /// Last cadence state actually applied (None = not yet applied).
    applied_hidden: Mutex<Option<bool>>,
    /// Telemetry push gate: while hidden, samples are buffered here
    /// instead of being pushed into the WKWebView (see PushGate).
    gate: Mutex<PushGate>,
    // Phase 5 services.
    settings: Mutex<Settings>,
    journal: Mutex<Journal>,
    history: HistoryStore,
    /// Persistent metric history (SQLite tiered rollups beside
    /// the event journal - see metric_history.rs).
    metric_history: MetricHistory,
    /// Disk health cache (disk_health.rs, Beszel item 2): latest
    /// S.M.A.R.T. snapshot per physical disk, refreshed hourly.
    disk_health: Mutex<Vec<disk_health::DiskHealth>>,
    /// Instant of the last disk-health collection start (None =
    /// never). Guards the hourly cadence in the watchdog and the
    /// on-demand command.
    last_disk_check: Mutex<Option<Instant>>,
    event_log: Mutex<EventLog>,
    alerts: Mutex<AlertEngine>,
    insights: Mutex<InsightEngine>,
    /// Rolling sample ring (Swift: ProcessEngine.history, cap 300).
    ring: Mutex<VecDeque<EnrichedSample>>,
    /// Latest thermal level (NSProcessInfo via the shim; refreshed
    /// by the watchdog — it changes on a minutes timescale).
    thermal: AtomicI64,
    last_thermal: AtomicI64,
    last_pressure: Mutex<i32>,
    swap_was_in_use: AtomicBool,
    /// Engine poll cache (facts + the get_engines JSON payload).
    engines: Mutex<Vec<monitors::EngineFact>>,
    engines_json: Mutex<String>,
    /// Top-12 processes + count, refreshed on the watchdog tick.
    top_processes: Mutex<Vec<pulse_processes::ProcInfo>>,
    proc_count: Mutex<usize>,
    fleet: Mutex<Option<fleet::Fleet>>,
    tray: Mutex<Option<TrayHandles>>,
    last_insights_json: Mutex<String>,
    /// Hidden-state UI-surface heartbeat (Phase 5 trim): while the
    /// window is hidden, the menu-bar tray and Dock tile update at
    /// most once per 15 s — the same heartbeat as the webview
    /// keep-alive — instead of per sample. Per-sample tray/Dock
    /// updates were the largest single hidden cost in the app
    /// process (ablation: ~0.43 of ~1.02 points on the twin).
    last_surface: Mutex<Option<Instant>>,
    /// Epoch seconds of the last hidden→visible transition. The
    /// watchdog and engine threads watch it so their hidden-state
    /// cadences refresh promptly after a restore.
    restore_poke: AtomicI64,
    /// Verdict cache (Neon 038 R43): the Security-framework
    /// evaluation behind verdict_for_pid is the expensive half of
    /// get_verdict, and its inputs — the binary on disk — cannot
    /// change over a process instance's life, so verdicts are
    /// cached per (pid, start_epoch). Ancestry is NOT cached: it
    /// is rebuilt from each fresh snapshot (it can legitimately
    /// change when a process is reparented).
    verdict_cache: Mutex<HashMap<(i32, u64), String>>,
}

/// Telemetry push gate (Phase 3 follow-up optimization) — unchanged
/// semantics: while hidden, samples accumulate in `backlog`; a
/// genuine `telemetry` keep-alive is still pushed at a low rate
/// (this WebKit build's UI process only settles while the real
/// event-delivery cycle keeps turning over); on restore the backlog
/// flushes as ONE `telemetry-backlog` event. No sample is lost.
struct PushGate {
    buffering: bool,
    backlog: VecDeque<serde_json::Value>,
    last_push: Option<Instant>,
}

fn keepalive_interval() -> Option<Duration> {
    Some(Duration::from_secs(15))
}

/// 0.2 Hz x 10 h. Beyond any real hidden stretch; if it is ever hit
/// the oldest samples are dropped (the charts keep a 120-point
/// window regardless) rather than growing memory without bound.
const BACKLOG_CAP: usize = 7200;

impl AppState {
    fn send_cmd(&self, line: &str) {
        if let Some(tx) = self.cmd_tx.lock().unwrap().as_ref() {
            let _ = tx.send(line.to_string());
        }
    }
    /// The visible cadence command for the user's sampling setting
    /// (1 s -> 1 Hz, 2 s -> 0.5 Hz, 5 s -> 0.2 Hz).
    fn visible_cadence_cmd(&self) -> String {
        let interval = self.settings.lock().unwrap().sampling_interval;
        let hz = 1.0 / interval;
        if (hz - hz.round()).abs() < 0.001 {
            format!("cmd cadence {}", hz as i64)
        } else {
            format!("cmd cadence {:.2}", hz)
        }
    }
    /// Apply the cadence for `hidden` iff it differs from the last
    /// applied state — transitions only, never a repeated command.
    fn apply_cadence(&self, hidden: bool) {
        let mut applied = self.applied_hidden.lock().unwrap();
        if *applied != Some(hidden) {
            if hidden {
                self.send_cmd("cmd cadence 0.2");
            } else {
                // Resume before cadence on every show/restore: the
                // sampler's pause flag is cleared ONLY by an explicit
                // resume, never by a cadence change — a leftover pause
                // (the app parks the sampler on exit, and the daemon
                // can outlive it) otherwise leaves the gauges blank
                // forever. Root cause of the Dec 8, 2026 blank-gauges
                // incident; see also the connect path in socket_loop.
                self.send_cmd("cmd resume");
                let cmd = self.visible_cadence_cmd();
                self.send_cmd(&cmd);
            }
            *applied = Some(hidden);
        }
    }
    /// Force the next reconcile to re-apply (settings changed, or a
    /// fresh daemon connection started at its own default).
    fn invalidate_cadence(&self) {
        *self.applied_hidden.lock().unwrap() = None;
    }
}

/// Effective presentation: frontend signal OR native window state
/// (minimized / not visible — the latter covers Cmd+H app-hiding)
/// OR the display being asleep (Neon 038 R01: the window can be
/// "visible" while nothing is painting — a sleeping display gets
/// the full hidden treatment, 0.2 Hz sampling + push buffering,
/// and the wake is a restore like any other).
/// On a transition the frontend is told via a `presentation` event so
/// it can stop all DOM/canvas work while hidden.
fn reconcile_cadence(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut hidden = state.ui_hidden.load(Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("main") {
        if win.is_minimized().unwrap_or(false) || !win.is_visible().unwrap_or(true) {
            hidden = true;
        }
    }
    if shim::display_asleep() {
        hidden = true;
    }
    let before = *state.applied_hidden.lock().unwrap();
    state.apply_cadence(hidden);
    if before != Some(hidden) {
        if hidden {
            state.gate.lock().unwrap().buffering = true;
        } else {
            state
                .restore_poke
                .store(now_epoch() as i64, Ordering::SeqCst);
            // First sample after a restore paints the tray/Dock
            // immediately instead of waiting out the surface
            // throttle (Neon 038 R12).
            *state.last_surface.lock().unwrap() = None;
            let mut gate = state.gate.lock().unwrap();
            gate.buffering = false;
            if !gate.backlog.is_empty() {
                let drained: Vec<serde_json::Value> = gate.backlog.drain(..).collect();
                let _ = app.emit("telemetry-backlog", drained);
            }
        }
        let _ = app.emit("presentation", hidden);
    }
}

/// Convert one raw daemon sample into the compact dashboard payload
/// (Phase 3): scalars only, pre-rounded, temperature aggregate
/// computed here. Phase 5 enriches it with pressure / swap / thermal
/// from `extra`, plus memory breakdown, network throughput, and load.
fn compact_sample(
    state: &AppState,
    v: &serde_json::Value,
    extra: &EnrichedSample,
) -> Option<serde_json::Value> {
    let ts = v.get("timestamp")?.as_f64()?;
    let r1 = |o: Option<&serde_json::Value>| {
        o.and_then(|x| x.as_f64()).map(|f| (f * 10.0).round() / 10.0)
    };
    let r2 = |o: Option<&serde_json::Value>| {
        o.and_then(|x| x.as_f64()).map(|f| (f * 100.0).round() / 100.0)
    };
    let (mut tmax, mut tname, mut tcount) = (None::<f64>, String::new(), 0usize);
    let mut sensor_list: Vec<(String, f64)> = Vec::new();
    if let Some(temps) = v.get("temps").and_then(|t| t.as_object()) {
        for (name, tv) in temps {
            if let Some(f) = tv.as_f64() {
                tcount += 1;
                let rounded = (f * 10.0).round() / 10.0;
                sensor_list.push((name.clone(), rounded));
                if tmax.map_or(true, |m| f > m) {
                    tmax = Some(f);
                    tname = name.clone();
                }
            }
        }
    }
    sensor_list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let sensors_json: Vec<serde_json::Value> = sensor_list
        .into_iter()
        .map(|(n, c)| serde_json::json!({ "name": n, "c": c }))
        .collect();

    let mem_used = v.get("mem_used").and_then(|x| x.as_f64());
    let mem_total = v.get("mem_total").and_then(|x| x.as_f64());
    let mem_pct = match (mem_used, mem_total) {
        (Some(u), Some(t)) if t > 0.0 => Some((u / t * 1000.0).round() / 10.0),
        _ => None,
    };
    let mem_bd = pulse_telemetry::mem_breakdown().unwrap_or_default();
    let net = state.net_sampler.lock().unwrap().sample();
    let load = system_info::read_load_avg();
    let uptime_s = system_info::read_uptime_seconds();

    Some(serde_json::json!({
        "timestamp": ts,
        "cpu_util": r1(v.get("cpu_util")),
        "gpu_util": r1(v.get("gpu_util")),
        "gpu_w": r2(v.get("gpu_w")),
        "cpu_w": r2(v.get("cpu_w")),
        "dram_w": r2(v.get("dram_w")),
        "ane_w": r2(v.get("ane_w")),
        "temp_max": tmax.map(|f| (f * 10.0).round() / 10.0),
        "temp_name": if tcount > 0 { serde_json::Value::String(tname) } else { serde_json::Value::Null },
        "temp_count": tcount,
        "temps": sensors_json,
        "mem_used": mem_used,
        "mem_total": mem_total,
        "mem_pct": mem_pct,
        "mem_active": mem_bd.active_bytes,
        "mem_wired": mem_bd.wired_bytes,
        "mem_compressed": mem_bd.compressed_bytes,
        "mem_inactive": mem_bd.inactive_bytes,
        "mem_pressure": extra.mem_pressure,
        "pressure_label": monitors::pressure_label(extra.mem_pressure),
        "swap_used": extra.swap_used,
        "swap_total": extra.swap_total,
        "thermal": extra.thermal,
        "thermal_label": monitors::thermal_label(extra.thermal),
        "net_rx_bps": net.rx_bytes_per_sec,
        "net_tx_bps": net.tx_bytes_per_sec,
        "net_total_rx": net.total_rx_bytes,
        "net_total_tx": net.total_tx_bytes,
        "net_iface": net.active_iface,
        "load_1": load[0],
        "load_5": load[1],
        "load_15": load[2],
        "uptime_s": uptime_s,
    }))
}

/// Extract maximum die temperature from a raw daemon sample's `temps` object.
fn extract_temp_max(v: &serde_json::Value) -> Option<f64> {
    let temps = v.get("temps")?.as_object()?;
    let mut max_t: Option<f64> = None;
    for tv in temps.values() {
        if let Some(f) = tv.as_f64() {
            if f.is_finite() && max_t.map_or(true, |m| f > m) {
                max_t = Some(f);
            }
        }
    }
    max_t.map(|f| (f * 10.0).round() / 10.0)
}

/// Build the enriched sample for one raw daemon line: daemon fields
/// plus the app-side pressure/swap sysctls and the cached thermal.
fn enrich(state: &AppState, v: &serde_json::Value) -> EnrichedSample {
    let mem_used = v.get("mem_used").and_then(|x| x.as_u64()).unwrap_or(0);
    let mem_total = v.get("mem_total").and_then(|x| x.as_u64()).unwrap_or(0);
    let free_fraction = if mem_total > 0 {
        1.0 - mem_used as f64 / mem_total as f64
    } else {
        1.0
    };
    let (swap_used, swap_total) = monitors::read_swap();
    EnrichedSample {
        ts: v.get("timestamp").and_then(|x| x.as_f64()).unwrap_or(0.0),
        cpu_util: v.get("cpu_util").and_then(|x| x.as_f64()).unwrap_or(0.0),
        gpu_util: v.get("gpu_util").and_then(|x| x.as_f64()),
        gpu_w: v.get("gpu_w").and_then(|x| x.as_f64()),
        mem_used,
        mem_total,
        mem_pressure: monitors::read_pressure(free_fraction),
        swap_used,
        swap_total,
        thermal: state.thermal.load(Ordering::SeqCst),
        temp_max: extract_temp_max(v),
    }
}

/// Per-sample service work (Swift: ProcessEngine.publish + the
/// AlertService subscription): history/event transitions, alerts,
/// tray + Dock updates. Runs on the socket thread; everything here
/// is O(1) except the alert culprit lookup, which happens only on a
/// fire.
fn on_sample(app: &AppHandle, state: &AppState, raw: &serde_json::Value, s: &EnrichedSample) {
    // Sample ring (cap 300, Swift's historyLimit).
    {
        let mut ring = state.ring.lock().unwrap();
        ring.push_back(*s);
        while ring.len() > 300 {
            ring.pop_front();
        }
    }

    // Thermal transitions persist to the history store; pressure and
    // swap transitions post to the session event log (Swift parity).
    let prev_thermal = state.last_thermal.swap(s.thermal, Ordering::SeqCst);
    if prev_thermal != s.thermal && prev_thermal != i64::MIN {
        state.history.append(
            "thermal-transition",
            &format!(
                "Thermal state {} → {}",
                monitors::thermal_label(prev_thermal),
                monitors::thermal_label(s.thermal)
            ),
            Some(s.thermal as f64),
            s.ts,
        );
        state.event_log.lock().unwrap().post(
            "thermal",
            &format!(
                "Thermal state {} → {}",
                monitors::thermal_label(prev_thermal),
                monitors::thermal_label(s.thermal)
            ),
            s.ts,
        );
    }
    {
        let mut last_pressure = state.last_pressure.lock().unwrap();
        if *last_pressure != 0 && *last_pressure != s.mem_pressure {
            state.event_log.lock().unwrap().post(
                "pressure",
                &format!(
                    "Memory pressure {} → {}",
                    monitors::pressure_label(*last_pressure).to_lowercase(),
                    monitors::pressure_label(s.mem_pressure).to_lowercase()
                ),
                s.ts,
            );
        }
        *last_pressure = s.mem_pressure;
    }
    let swap_in_use = s.swap_used > 0;
    let prev_swap = state.swap_was_in_use.swap(swap_in_use, Ordering::SeqCst);
    if swap_in_use != prev_swap {
        let msg = if swap_in_use {
            format!("Swap now in use ({})", monitors::fmt_bytes(s.swap_used))
        } else {
            "Swap drained — no longer in use".to_string()
        };
        state.event_log.lock().unwrap().post("spike", &msg, s.ts);
    }

    // Alerts.
    {
        let settings = state.settings.lock().unwrap().clone();
        let mut alerts = state.alerts.lock().unwrap();
        let mut log = state.event_log.lock().unwrap();
        alerts.evaluate(s, &settings, || top_process_now(state), &mut log);
    }

    // Menu-bar tray + live Dock tile: headline values on a surface
    // cadence — every ~2.5 s while visible (Neon 038 R12: per-sample
    // updates bought nothing glanceable; the values move on a
    // seconds timescale), and while hidden both ride the 15 s
    // UI-surface heartbeat (see AppState.last_surface): the values
    // are glanceable summaries, and the per-sample main-thread
    // dispatches behind them were the app's biggest hidden cost.
    // A restore resets the clock (reconcile_cadence), so the first
    // sample after a restore always paints immediately.
    let hidden = *state.applied_hidden.lock().unwrap() == Some(true);
    let surface_due = {
        let mut last = state.last_surface.lock().unwrap();
        let interval = if hidden {
            Duration::from_secs(15)
        } else {
            Duration::from_millis(2500)
        };
        let due = last.map_or(true, |t| t.elapsed() >= interval);
        if due {
            *last = Some(Instant::now());
        }
        due
    };
    if surface_due {
        update_tray(app, state, s);
    }

    // Live Dock tile (Settings-gated, default ON; renders CPU/GPU dual-arc
    // gauge, live waveform, Memory pill bar, and AI status jewel).
    if surface_due && state.settings.lock().unwrap().live_dock_icon {
        let hist: Vec<f64> = {
            let ring = state.ring.lock().unwrap();
            ring.iter()
                .rev()
                .take(48)
                .map(|x| x.cpu_fraction())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        };
        let gpu_frac = s.gpu_util.map(|g| (g / 100.0).clamp(0.0, 1.0));
        let mem_frac = if s.mem_total > 0 {
            (s.mem_used as f64 / s.mem_total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ai_state: i64 = {
            let engines = state.engines.lock().unwrap();
            if engines.iter().any(|e| e.online && e.active_generation) {
                2
            } else if engines.iter().any(|e| e.online) {
                1
            } else {
                0
            }
        };
        shim::dock_update(s.cpu_fraction(), gpu_frac, mem_frac, ai_state, &hist);
        #[cfg(target_os = "windows")]
        update_windows_live_icon(app, s.cpu_fraction(), gpu_frac, mem_frac, ai_state, &hist);
    }

    let _ = raw;
}

/// The current hottest process (name, cpu%) from the watchdog's
/// cached top list — refreshed every 5 s, which is the freshness the
/// alert/insight consumers need.
fn top_process_now(state: &AppState) -> Option<(String, f64)> {
    state
        .top_processes
        .lock()
        .unwrap()
        .first()
        .map(|p| (p.name.clone(), p.cpu_percent))
}

/// The last text pushed to each tray item. Menu writes are
/// change-gated: at idle most headline strings repeat from sample
/// to sample, and every set_text is a main-thread menu dispatch —
/// skipping the no-op writes is free fidelity (the menu shows the
/// same strings either way).
static TRAY_TEXTS: Mutex<[String; 6]> = Mutex::new([
    String::new(),
    String::new(),
    String::new(),
    String::new(),
    String::new(),
    String::new(),
]);

fn tray_set(item: &MenuItem<tauri::Wry>, idx: usize, text: String) {
    {
        let mut last = TRAY_TEXTS.lock().unwrap();
        if last[idx] == text {
            return;
        }
        last[idx] = text.clone();
    }
    let _ = item.set_text(text);
}

fn update_tray(app: &AppHandle, state: &AppState, s: &EnrichedSample) {
    let guard = state.tray.lock().unwrap();
    let Some(t) = guard.as_ref() else { return };
    let cpu_txt = format!("CPU: {}", monitors::fmt_percent(s.cpu_fraction()));
    tray_set(&t.cpu, 0, cpu_txt);
    tray_set(&t.mem, 1, format!(
        "Memory: {} / {} · {}",
        monitors::fmt_bytes(s.mem_used),
        monitors::fmt_bytes(s.mem_total),
        monitors::pressure_label(s.mem_pressure)
    ));
    tray_set(&t.thermal, 2, format!(
        "Thermal: {}",
        monitors::thermal_label(s.thermal)
    ));
    tray_set(&t.gpu, 3, match s.gpu_util {
        Some(g) => format!("GPU: {:.0}%", g),
        None => "GPU: —".to_string(),
    });
    tray_set(&t.top, 4, match top_process_now(state) {
        Some((name, cpu)) => format!(
            "Top process: {} · {}",
            name,
            monitors::fmt_cpu_percent(cpu)
        ),
        None => "Top process: —".to_string(),
    });
    // Live tok/s while an engine is actually generating (Swift's
    // provenance rule: no figure is shown unless it is measured).
    // Swift's popover omits the row when idle; a native menu item
    // can't be hidden portably, so the row reads "Inference: idle"
    // instead — the information is the same, the omission isn't.
    let live = {
        let engines = state.engines.lock().unwrap();
        engines
            .iter()
            .find(|e| e.active_generation && e.tps.map_or(false, |x| x > 0.0))
            .map(|e| (e.kind.clone(), e.tps.unwrap_or(0.0)))
    };
    match live {
        Some((kind, tps)) => {
            tray_set(&t.tps, 5, format!("{} generating · {:.1} tok/s (Measured)", kind, tps));
        }
        None => {
            tray_set(&t.tps, 5, "Inference: idle".to_string());
        }
    }
    if let Some(tray) = app.tray_by_id("main") {
        // Neon 038 R12: the tray title is a menu write on every
        // surface update; skip it when the rounded value is
        // unchanged (the common case at idle).
        let title = format!("{:.0}%", s.cpu_util);
        let mut last = TRAY_TITLE.lock().unwrap();
        if *last != title {
            *last = title.clone();
            drop(last);
            let _ = tray.set_title(Some(title));
        }
    }
}

/// The last title pushed to the menu-bar tray icon (see TRAY_TEXTS).
static TRAY_TITLE: Mutex<String> = Mutex::new(String::new());

#[cfg(target_os = "windows")]
static WIN_ICON_QUANT: Mutex<(i64, i64, i64, i64)> = Mutex::new((-1, -999, -1, -1));

#[cfg(target_os = "windows")]
fn update_windows_live_icon(
    app: &AppHandle,
    cpu: f64,
    gpu: Option<f64>,
    mem: f64,
    ai_state: i64,
    hist: &[f64],
) {
    let q = (
        (cpu * 100.0).round() as i64,
        gpu.map(|g| (g * 50.0).round() as i64).unwrap_or(-1),
        (mem * 50.0).round() as i64,
        ai_state,
    );
    {
        let mut last = WIN_ICON_QUANT.lock().unwrap();
        if *last == q {
            return;
        }
        *last = q;
    }
    let rgba = win_icon::render_live_icon(64, cpu, gpu, mem, ai_state, hist);
    let img = tauri::image::Image::new_owned(rgba, 64, 64);
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_icon(img.clone());
    }
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_icon(Some(img));
    }
}

#[cfg(target_os = "windows")]
fn reset_windows_icon(app: &AppHandle) {
    *WIN_ICON_QUANT.lock().unwrap() = (-1, -999, -1, -1);
    if let Some(icon) = app.default_window_icon() {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.set_icon(icon.clone());
        }
        if let Some(tray) = app.tray_by_id("main") {
            let _ = tray.set_icon(Some(icon.clone()));
        }
    }
}

// ---------------------------------------------------------------------------
// Telemetry bridge (Unix daemon socket on macOS; in-process thread on Windows)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn ensure_daemon(state: &AppState) {
    if UnixStream::connect(sock_path()).is_ok() {
        eprintln!("[pulse-app] telemetryd already serving the socket");
        return;
    }
    let _ = std::fs::create_dir_all(runtime_dir());
    match Command::new(daemon_bin())
        .arg("daemon")
        .arg("--socket")
        .arg(sock_path())
        .arg("--log")
        .arg(daemon_log_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => {
            eprintln!("[pulse-app] spawned pulse-telemetryd (pid {})", child.id());
            *state.daemon_child.lock().unwrap() = Some(child);
            state.daemon_spawned_by_us.store(true, Ordering::SeqCst);
            for _ in 0..50 {
                if UnixStream::connect(sock_path()).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        Err(e) => eprintln!("[pulse-app] failed to spawn telemetryd: {e}"),
    }
}

#[cfg(unix)]
fn socket_loop(app: AppHandle) {
    loop {
        match UnixStream::connect(sock_path()) {
            Ok(stream) => {
                eprintln!("[pulse-app] connected to telemetry socket");
                let (tx, rx) = mpsc::channel::<String>();
                *app.state::<AppState>().cmd_tx.lock().unwrap() = Some(tx);
                // Convergence fix (Dec 9, 2026): a fresh connection
                // must never inherit a paused sampler. The daemon
                // holds its pause state across app sessions (the app
                // sends "cmd pause" on exit and the daemon can
                // outlive the app), and a cadence command does NOT
                // clear the flag — on Dec 8, 2026 a leftover pause
                // left the gauges permanently blank while the daemon
                // was perfectly healthy. Resume unconditionally on
                // connect; the cadence reconcile below then applies
                // the right rate for the current presentation state.
                app.state::<AppState>().send_cmd("cmd resume");
                app.state::<AppState>().invalidate_cadence();
                reconcile_cadence(&app);

                let writer = match stream.try_clone() {
                    Ok(w) => w,
                    Err(_) => continue,
                };
                let writer_thread = std::thread::spawn(move || {
                    let mut w = writer;
                    for msg in rx {
                        if writeln!(w, "{msg}").is_err() {
                            break;
                        }
                        let _ = w.flush();
                    }
                });

                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                                let state = app.state::<AppState>();
                                let enriched = enrich(&state, &v);
                                let Some(c) = compact_sample(&state, &v, &enriched) else {
                                    continue;
                                };
                                on_sample(&app, &state, &v, &enriched);
                                let mut gate = state.gate.lock().unwrap();
                                if gate.buffering {
                                    if gate.backlog.len() >= BACKLOG_CAP {
                                        gate.backlog.pop_front();
                                    }
                                    gate.backlog.push_back(c);
                                    let due = match keepalive_interval() {
                                        Some(iv) => gate
                                            .last_push
                                            .map_or(true, |t| t.elapsed() >= iv),
                                        None => false,
                                    };
                                    if due {
                                        gate.last_push = Some(Instant::now());
                                        if let Some(newest) = gate.backlog.back().cloned() {
                                            let _ = app.emit("telemetry", newest);
                                        }
                                    }
                                } else {
                                    let _ = app.emit("telemetry", c);
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                *app.state::<AppState>().cmd_tx.lock().unwrap() = None;
                let _ = writer_thread.join();
                eprintln!("[pulse-app] telemetry socket closed; will reconnect");
            }
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_sampler_loop(app: AppHandle) {
    let mut sampler = pulse_telemetry::Sampler::new(pulse_telemetry::PowerMap::default());
    // Brief warm-up so first CPU delta is accurate.
    std::thread::sleep(Duration::from_millis(250));
    loop {
        let s = sampler.sample();
        let raw_str = s.to_json();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw_str) {
            let state = app.state::<AppState>();
            let temp_max = extract_temp_max(&v);
            shim::set_thermal_from_temp(temp_max);
            state
                .thermal
                .store(shim::thermal_state(), Ordering::SeqCst);
            let enriched = enrich(&state, &v);
            if let Some(c) = compact_sample(&state, &v, &enriched) {
                on_sample(&app, &state, &v, &enriched);
                let mut gate = state.gate.lock().unwrap();
                if gate.buffering {
                    if gate.backlog.len() >= BACKLOG_CAP {
                        gate.backlog.pop_front();
                    }
                    gate.backlog.push_back(c);
                    let due = match keepalive_interval() {
                        Some(iv) => gate.last_push.map_or(true, |t| t.elapsed() >= iv),
                        None => false,
                    };
                    if due {
                        gate.last_push = Some(Instant::now());
                        if let Some(newest) = gate.backlog.back().cloned() {
                            let _ = app.emit("telemetry", newest);
                        }
                    }
                } else {
                    let _ = app.emit("telemetry", c);
                }
            }
        }
        let sleep_secs = {
            let state = app.state::<AppState>();
            let hidden = *state.applied_hidden.lock().unwrap() == Some(true);
            if hidden {
                5.0
            } else {
                state.settings.lock().unwrap().sampling_interval.clamp(1.0, 5.0)
            }
        };
        std::thread::sleep(Duration::from_secs_f64(sleep_secs));
    }
}

// ---------------------------------------------------------------------------
// Engine polling (cache for the UI, insights, fleet, tray)
// ---------------------------------------------------------------------------

/// In-flight guard (Neon 038 R62): the engine thread's probe
/// section and the get_engines cold path share it, so a cold-cache
/// command can never overlap the scheduled probes with a duplicate
/// engine sweep.
static ENGINE_POLL_ACTIVE: AtomicBool = AtomicBool::new(false);

fn poll_engines_once() -> (Vec<pulse_ai::engines::EngineStatus>, String) {
    let handles = vec![
        std::thread::spawn(|| pulse_ai::engines::poll_ollama("127.0.0.1")),
        std::thread::spawn(|| pulse_ai::engines::poll_lmstudio("127.0.0.1")),
        std::thread::spawn(|| pulse_ai::engines::poll_llamacpp("127.0.0.1")),
        std::thread::spawn(|| pulse_ai::engines::poll_mlx("127.0.0.1")),
    ];
    let statuses: Vec<pulse_ai::engines::EngineStatus> = handles
        .into_iter()
        .map(|h| h.join().ok())
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    let parts: Vec<String> = statuses.iter().map(|s| s.to_json()).collect();
    (statuses, format!("[{}]", parts.join(",")))
}

/// The four engine slots, in display order.
const ENGINE_KINDS: [&str; 4] = ["ollama", "lmstudio", "llamacpp", "mlx"];

fn engine_slot_port(kind: &str) -> u16 {
    match kind {
        "ollama" => pulse_ai::engines::OLLAMA_PORT,
        "lmstudio" => pulse_ai::engines::LMSTUDIO_PORT,
        "llamacpp" => pulse_ai::engines::LLAMACPP_PORT,
        _ => pulse_ai::engines::MLX_PORT,
    }
}

fn engine_fact(s: &pulse_ai::engines::EngineStatus) -> monitors::EngineFact {
    let display = match s.kind.as_str() {
        "ollama" => "Ollama",
        "lmstudio" => "LM Studio",
        "llamacpp" => "llama.cpp",
        "mlx" => "MLX",
        other => other,
    };
    monitors::EngineFact {
        kind: display.to_string(),
        online: s.online,
        active_generation: s.requests_in_flight.map_or(false, |n| n > 0)
            || s.throughput_tps.map_or(false, |t| t > 0.0),
        loaded_memory_bytes: s
            .loaded_models
            .iter()
            .filter_map(|m| m.memory_bytes)
            .sum(),
        loaded_model_names: s.loaded_models.iter().map(|m| m.name.clone()).collect(),
        tps: s.throughput_tps,
    }
}

fn engine_thread(app: AppHandle) {
    // Poll scheduling (Neon 038 R38/R62). Each engine has its own
    // due time: online engines re-poll on the presentation cadence
    // (10 s visible / 30 s hidden — Swift parity, as before), while
    // offline engines back off 30 s, then 60 s, instead of being
    // re-probed every cycle. llama.cpp (8081) and MLX (8080) are
    // probed on distinct ports — production llama.cpp serves on
    // :8081 (corrected Dec 9, 2026) — so MLX is probed normally.
    // The shared-port guard below still engages if the two ports
    // are ever set equal again: MLX would be reported offline with
    // the reason and NOT probed (its /v1/models probe would land
    // on llama.cpp and could be misread as MLX being online).
    // Ollama's /api/version is fetched once and cached until an
    // offline transition clears it. A restore makes every engine
    // due immediately. The loop wakes every 5 s to notice state
    // changes; only the probes cost anything.
    let mut statuses: Vec<pulse_ai::engines::EngineStatus> = ENGINE_KINDS
        .iter()
        .map(|k| {
            pulse_ai::engines::EngineStatus::offline(
                k,
                "127.0.0.1",
                engine_slot_port(k),
                "not polled yet".into(),
                "",
            )
        })
        .collect();
    let mut next_due = [Instant::now(); 4];
    let mut offline_streak = [0u32; 4];
    let mut ollama_version: Option<String> = None;
    let mut last_poke: i64 = 0;
    loop {
        // Wait until some engine is due or a restore lands (5 s
        // slices, so presentation changes are noticed promptly).
        loop {
            let state = app.state::<AppState>();
            let poke = state.restore_poke.load(Ordering::SeqCst);
            if poke != last_poke {
                last_poke = poke;
                next_due = [Instant::now(); 4];
            }
            if next_due.iter().any(|t| *t <= Instant::now()) {
                break;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        let hidden = {
            let state = app.state::<AppState>();
            let applied = *state.applied_hidden.lock().unwrap();
            applied == Some(true)
        };
        let now = Instant::now();
        let due: Vec<bool> = next_due.iter().map(|t| *t <= now).collect();
        // Probe the due engines in parallel — except MLX, which is
        // decided once llama.cpp's state for this cycle is known.
        ENGINE_POLL_ACTIVE.store(true, Ordering::SeqCst);
        let fetch_version = ollama_version.is_none();
        let mut handles = Vec::new();
        for (i, kind) in ENGINE_KINDS.iter().enumerate().take(3) {
            if !due[i] {
                continue;
            }
            let kind = kind.to_string();
            handles.push(std::thread::spawn(move || {
                let s = match kind.as_str() {
                    "ollama" => {
                        pulse_ai::engines::poll_ollama_opts("127.0.0.1", fetch_version)
                    }
                    "lmstudio" => pulse_ai::engines::poll_lmstudio("127.0.0.1"),
                    _ => pulse_ai::engines::poll_llamacpp("127.0.0.1"),
                };
                (kind, s)
            }));
        }
        let mut probed: Vec<(String, pulse_ai::engines::EngineStatus)> =
            handles.into_iter().filter_map(|h| h.join().ok()).collect();
        if due[3] {
            let llama_online = probed
                .iter()
                .find(|(k, _)| k.as_str() == "llamacpp")
                .map(|(_, s)| s.online)
                .unwrap_or(statuses[2].online);
            // Shared-port guard (Neon 038 R62): suppress the MLX
            // probe only when llama.cpp answers on the SAME port
            // MLX would be probed on. Since Dec 9, 2026 llama.cpp
            // is probed on 8081 and MLX on 8080, so this does not
            // engage and MLX is probed directly.
            if llama_online
                && pulse_ai::engines::LLAMACPP_PORT == pulse_ai::engines::MLX_PORT
            {
                probed.push((
                    "mlx".to_string(),
                    pulse_ai::engines::EngineStatus::offline(
                        "mlx",
                        "127.0.0.1",
                        pulse_ai::engines::MLX_PORT,
                        format!(
                            "port {} is serving llama.cpp",
                            pulse_ai::engines::MLX_PORT
                        ),
                        "MLX and llama.cpp share a port; the port answered as llama.cpp",
                    ),
                ));
            } else {
                let s = pulse_ai::engines::poll_mlx("127.0.0.1");
                probed.push(("mlx".to_string(), s));
            }
        }
        ENGINE_POLL_ACTIVE.store(false, Ordering::SeqCst);
        // Fold the results in and schedule each engine's next due.
        let online_interval =
            if hidden { Duration::from_secs(30) } else { Duration::from_secs(10) };
        for (kind, mut status) in probed {
            let idx = ENGINE_KINDS.iter().position(|k| *k == kind).unwrap();
            if kind == "ollama" {
                if status.online {
                    if status.version.is_some() {
                        ollama_version = status.version.clone();
                    } else {
                        status.version = ollama_version.clone();
                    }
                } else {
                    ollama_version = None;
                }
            }
            if status.online {
                offline_streak[idx] = 0;
                next_due[idx] = Instant::now() + online_interval;
            } else {
                offline_streak[idx] = offline_streak[idx].saturating_add(1);
                let backoff = if offline_streak[idx] <= 1 { 30 } else { 60 };
                next_due[idx] = Instant::now() + Duration::from_secs(backoff);
            }
            statuses[idx] = status;
        }
        // Publish facts + JSON, and the fleet summary that follows
        // the same numbers Swift publishes.
        let state = app.state::<AppState>();
        let facts: Vec<monitors::EngineFact> = statuses.iter().map(engine_fact).collect();
        let parts: Vec<String> = statuses.iter().map(|s| s.to_json()).collect();
        *state.engines_json.lock().unwrap() = format!("[{}]", parts.join(","));
        *state.engines.lock().unwrap() = facts;
        let fleet = state.fleet.lock().unwrap().clone();
        if let Some(f) = fleet.as_ref() {
            let engines_n = {
                let engines = state.engines.lock().unwrap();
                engines.iter().filter(|e| e.online).count() as i64
            };
            let models_n: i64 = statuses
                .iter()
                .filter(|s| s.online)
                .map(|s| s.loaded_models.len() as i64)
                .sum();
            let (cpu, memfree) = {
                let ring = state.ring.lock().unwrap();
                match ring.back() {
                    Some(s) => (s.cpu_fraction(), s.mem_free_fraction()),
                    None => (0.0, 0.0),
                }
            };
            f.set_summary(fleet::Summary {
                engines: engines_n,
                models: models_n,
                cpu,
                memfree,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Disk health (disk_health.rs, Beszel item 2): hourly S.M.A.R.T.
// collection. The watchdog only decides when a run is due; the
// collection itself runs on its own thread so a slow `diskutil`
// can never stall the watchdog tick.
// ---------------------------------------------------------------------------

/// One disk-health collection cycle: collect, compare with the
/// cached snapshot, fire the existing alert engine + journal a
/// `disk-failing` line on transitions into Failing, persist the
/// snapshots in the metric-history store, and replace the cache.
/// Unknown disks never alert; a disk already Failing at first
/// sight does alert (no prior "known failing" state).
fn collect_disk_health(app: &AppHandle) {
    let disks = disk_health::collect(Duration::from_secs(10));
    let state = app.state::<AppState>();
    let ts = now_epoch_f();
    let prev = state.disk_health.lock().unwrap().clone();
    for disk in &disks {
        let previous = prev.iter().find(|d| d.device == disk.device);
        if disk_health::should_alert(previous, disk) {
            let summary = disk_health::alert_summary(disk);
            {
                let mut alerts = state.alerts.lock().unwrap();
                let mut log = state.event_log.lock().unwrap();
                alerts.disk_failing(disk, ts, &mut log);
            }
            state.history.append("disk-failing", &summary, None, ts);
        }
    }
    state.metric_history.with_connection(|conn| {
        for disk in &disks {
            let _ = disk_health::record_snapshot(conn, disk);
        }
    });
    *state.disk_health.lock().unwrap() = disks;
}

/// Is a disk-health collection due? First run, or >= 60 min since
/// the last collection started (Beszel's SMART_INTERVAL default).
fn disk_check_due(state: &AppState) -> bool {
    state
        .last_disk_check
        .lock()
        .unwrap()
        .map_or(true, |t| t.elapsed() >= Duration::from_secs(3600))
}

/// Mark a collection as started (so a second trigger cannot start
/// a duplicate run while the first is still collecting) and run it
/// on a fresh thread.
fn trigger_disk_check(app: &AppHandle) {
    let state = app.state::<AppState>();
    *state.last_disk_check.lock().unwrap() = Some(Instant::now());
    let app2 = app.clone();
    std::thread::spawn(move || collect_disk_health(&app2));
}

// ---------------------------------------------------------------------------
// Watchdog: cadence reconcile, thermal refresh, top-process cache,
// insights, fleet refresh (Swift's 5 s insight loop + 10 s fleet tick)
// ---------------------------------------------------------------------------

fn watchdog_thread(app: AppHandle) {
    let mut tick: u64 = 0;
    let mut last_poke: i64 = 0;
    // Insight emit guard (Neon 038 R20): the last SEMANTIC key
    // emitted and when — see the insights block below.
    let mut last_insight_key = String::new();
    let mut last_insight_emit: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        tick += 1;
        let state = app.state::<AppState>();
        // Metric history (metric_history.rs): flush each completed
        // minute's aggregates from the ring into the SQLite store,
        // and run the tiered rollup + expiry when due (~10 min).
        // Both are no-ops when nothing is due.
        {
            let now = now_epoch() as i64;
            if state.metric_history.minute_flush_due(now) {
                let ring = state.ring.lock().unwrap();
                state.metric_history.flush_completed_minutes(&ring, now);
            }
            state.metric_history.maintenance_if_due(now);
        }
        // Disk health (disk_health.rs, Beszel item 2): hourly
        // S.M.A.R.T. collection, decided here, run on its own
        // thread — a slow diskutil never stalls this tick.
        if disk_check_due(&state) {
            trigger_disk_check(&app);
        }
        reconcile_cadence(&app);
        // Hidden-state cadences (Phase 5 trim): while the window is
        // hidden, the expensive background duties slow down — the
        // process collect to 60 s, insights to 30 s, thermal to
        // 10 s — and a restore pokes each of them once immediately.
        // Visible cadences are exactly Swift's, unchanged.
        let hidden = *state.applied_hidden.lock().unwrap() == Some(true);
        let poke = state.restore_poke.load(Ordering::SeqCst);
        let restored = poke != last_poke;
        last_poke = poke;

        // Thermal level (NSProcessInfo via the shim).
        if !hidden || tick % 2 == 0 {
            state
                .thermal
                .store(shim::thermal_state(), Ordering::SeqCst);
        }

        // Top-process cache + count (also feeds alerts + insights).
        // The full collect runs on Swift's background publication
        // cadence (10 s — backgroundProcessPublishInterval); the
        // thermal/cadence duties above stay on the 5 s tick. While
        // hidden it runs every 60 s instead (the cache's consumers
        // are the tray row, the palette, and the alert culprit
        // lookup — none of them live while hidden).
        let collect_due = restored || if hidden { tick % 12 == 0 } else { tick % 2 == 0 };
        if collect_due || state.top_processes.lock().unwrap().is_empty() {
            let mut collector = state.collector.lock().unwrap();
            // Neon 038 R59: only the top 12 are ever read from
            // this cache — collect_top runs the same measurement
            // pass (its cross-tick kinfo cache is where the real
            // saving lives) and partially selects the head instead
            // of fully sorting ~500 rows.
            let (top, total) = collector.collect_top(12);
            *state.proc_count.lock().unwrap() = total;
            *state.top_processes.lock().unwrap() = top;
        }

        // Insights (Neon 038 R20/R21). While hidden the evaluation
        // loop pauses entirely — nobody can see the list, the ring
        // keeps filling at 0.2 Hz, and the restore poke above
        // re-evaluates from it immediately. Under Low Power Mode
        // the visible cadence stretches to 30 s. The emit is
        // guarded by a SEMANTIC key — rule id, warning flag,
        // provenance, window text — instead of the raw JSON:
        // insight titles embed volatile figures (swap bytes,
        // window averages), so the old string compare emitted on
        // nearly every evaluation. The figures still refresh: via
        // a 60 s slow emit, and get_insights always serves the
        // latest evaluation from last_insights_json.
        let low_power = shim::low_power_mode();
        let insights_due = restored || (!hidden && (!low_power || tick % 6 == 0));
        if insights_due {
            let ring = state.ring.lock().unwrap().clone();
            let engines = state.engines.lock().unwrap().clone();
            let top = top_process_now(&state);
            let mut engine = state.insights.lock().unwrap();
            let found = engine.evaluate(&ring, &engines, top.as_ref());
            let parts: Vec<String> = found.iter().map(|i| i.to_json()).collect();
            let json = format!("[{}]", parts.join(","));
            let key = found
                .iter()
                .map(|i| format!("{}|{}|{}|{}", i.id, i.is_warning, i.provenance, i.window_text))
                .collect::<Vec<_>>()
                .join(";");
            *state.last_insights_json.lock().unwrap() = json.clone();
            let slow_refresh =
                last_insight_emit.map_or(true, |t| t.elapsed() >= Duration::from_secs(60));
            if key != last_insight_key || slow_refresh {
                last_insight_key = key;
                last_insight_emit = Some(Instant::now());
                let _ = app.emit("insights", serde_json::Value::Array(
                    serde_json::from_str(&json).unwrap_or_default(),
                ));
            }
        }

        // Fleet refresh on Swift's 10 s tick. The advertised TXT
        // summary is refreshed from here as well as from the engine
        // thread. Neon 038 R39: while hidden OR in Low Power Mode
        // the whole fleet duty (summary + refresh/prune) backs off
        // to 30 s — still inside the 45 s staleness prune, so peers
        // keep seeing this Mac as present — and a restore runs it
        // immediately.
        let fleet_fast = !hidden && !low_power;
        if restored || (tick % 2 == 0 && (fleet_fast || tick % 6 == 0)) {
            {
                if let Some(f) = state.fleet.lock().unwrap().as_ref() {
                    let engines = state.engines.lock().unwrap();
                    let engines_n = engines.iter().filter(|e| e.online).count() as i64;
                    let models_n: i64 = engines
                        .iter()
                        .filter(|e| e.online)
                        .map(|e| e.loaded_model_names.len() as i64)
                        .sum();
                    let (cpu, memfree) = {
                        let ring = state.ring.lock().unwrap();
                        match ring.back() {
                            Some(s) => (s.cpu_fraction(), s.mem_free_fraction()),
                            None => (0.0, 0.0),
                        }
                    };
                    f.set_summary(fleet::Summary {
                        engines: engines_n,
                        models: models_n,
                        cpu,
                        memfree,
                    });
                }
            }
            let changes = match state.fleet.lock().unwrap().as_ref() {
                Some(f) => f.refresh(),
                None => Vec::new(),
            };
            if !changes.is_empty() {
                for change in &changes {
                    match change {
                        fleet::FleetChange::Joined(text) => {
                            state
                                .event_log
                                .lock()
                                .unwrap()
                                .post("fleet", text, now_epoch_f());
                        }
                        fleet::FleetChange::Left => {
                            state.event_log.lock().unwrap().post(
                                "fleet",
                                "A Pulse Mac left the local network.",
                                now_epoch_f(),
                            );
                        }
                    }
                }
                if let Some(f) = state.fleet.lock().unwrap().as_ref() {
                    let peers: serde_json::Value =
                        serde_json::from_str(&f.peers_json()).unwrap_or_default();
                    let _ = app.emit("fleet", peers);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Frontend visibility signal (document.visibilitychange). Applied
/// immediately; the backend watchdog reconciles native state too.
#[tauri::command]
fn set_presentation(app: AppHandle, state: State<'_, AppState>, hidden: bool) {
    state.ui_hidden.store(hidden, Ordering::SeqCst);
    reconcile_cadence(&app);
}

/// Engine statuses from the 10 s poll cache (the dashboard's 5 s
/// refresh reads the cache; a cold cache falls back to a live poll).
#[tauri::command]
async fn get_engines(state: State<'_, AppState>) -> Result<String, String> {
    let cached = state.engines_json.lock().unwrap().clone();
    if !cached.is_empty() {
        return Ok(cached);
    }
    Ok(tauri::async_runtime::spawn_blocking(|| {
        // In-flight guard (Neon 038 R62): if the engine thread is
        // mid-probe, don't launch a duplicate sweep — the cache it
        // is about to fill serves the next refresh (5 s later).
        if ENGINE_POLL_ACTIVE.swap(true, Ordering::SeqCst) {
            return "[]".to_string();
        }
        let (_, json) = poll_engines_once();
        ENGINE_POLL_ACTIVE.store(false, Ordering::SeqCst);
        json
    })
    .await
    .unwrap_or_else(|_| "[]".into()))
}

#[tauri::command]
async fn get_inventory() -> String {
    tauri::async_runtime::spawn_blocking(|| {
        let home = home();
        let (entries, ollama) = pulse_ai::inventory::scan_all(&home);
        let entries_json = pulse_ai::inventory::entries_to_json(&entries);
        format!(
            "{{\"entries\":{},\"ollama\":{{\"model_count\":{},\"total_blob_bytes\":{},\"orphan_blob_bytes\":{}}}}}",
            entries_json,
            ollama.entries.len(),
            ollama.total_blob_bytes,
            ollama.orphan_blob_bytes
        )
    })
    .await
    .unwrap_or_else(|_| "{\"entries\":[]}".into())
}

#[tauri::command]
fn get_processes(state: State<'_, AppState>) -> String {
    let mut collector = state.collector.lock().unwrap();
    let procs = collector.collect();
    let parts: Vec<String> = procs.iter().map(|p| p.to_json()).collect();
    format!("[{}]", parts.join(","))
}

/// The hottest 12 (Swift: topProcesses) from the watchdog cache —
/// the command palette and Fleet view read this slice.
#[tauri::command]
fn get_top_processes(state: State<'_, AppState>) -> String {
    let top = state.top_processes.lock().unwrap();
    let parts: Vec<String> = top.iter().map(|p| p.to_json()).collect();
    format!("[{}]", parts.join(","))
}

/// Verdict inspector data for one pid: the process snapshot, the
/// full SigningService verdict, and the ancestry chain (root last —
/// the frontend reverses for display, as Swift does).
#[tauri::command]
async fn get_verdict(state: State<'_, AppState>, pid: i32) -> Result<String, String> {
    let (snapshot, all) = {
        let mut collector = state.collector.lock().unwrap();
        let all = collector.collect();
        (all.iter().find(|p| p.pid == pid).cloned(), all)
    };
    let Some(proc_) = snapshot else {
        return Ok("{\"found\":false}".to_string());
    };
    let proc_json = proc_.to_json();
    // Neon 038 R43: cache the verdict per (pid, start_epoch) —
    // verdict_for_pid runs the full Security-framework evaluation
    // on every call and its inputs cannot change over a process
    // instance's life. (Only keyed when the start is known; a 0
    // start means the identity is unconfirmed, so those always
    // evaluate fresh.) Ancestry below is deliberately NOT cached.
    let verdict_json = if proc_.start_epoch > 0 {
        let key = (pid, proc_.start_epoch);
        let cached = state.verdict_cache.lock().unwrap().get(&key).cloned();
        match cached {
            Some(json) => json,
            None => {
                let json = tauri::async_runtime::spawn_blocking(move || {
                    pulse_processes::verdict::verdict_for_pid(pid).to_json()
                })
                .await
                .unwrap_or_else(|_| "null".into());
                let mut cache = state.verdict_cache.lock().unwrap();
                if cache.len() > 512 {
                    cache.clear();
                }
                cache.insert(key, json.clone());
                json
            }
        }
    } else {
        tauri::async_runtime::spawn_blocking(move || {
            pulse_processes::verdict::verdict_for_pid(pid).to_json()
        })
        .await
        .unwrap_or_else(|_| "null".into())
    };
    // Swift builds the chain from its snapshot map (ancestry(of:)),
    // not from a kernel walk — see ancestry_from's note.
    let chain = pulse_processes::ancestry_from(&all, pid);
    let chain_parts: Vec<String> = chain
        .iter()
        .map(|(p, pp, name)| {
            format!(
                "{{\"pid\":{},\"ppid\":{},\"name\":\"{}\"}}",
                p,
                pp,
                pulse_processes::json_esc(name)
            )
        })
        .collect();
    Ok(format!(
        "{{\"found\":true,\"process\":{},\"verdict\":{},\"genealogy\":[{}]}}",
        proc_json,
        verdict_json,
        chain_parts.join(",")
    ))
}

/// Termination — a direct port of ProcessEngine.terminate's
/// validation (the checks live here, not just in the UI):
///   * pid must be > 1 and not Pulse itself;
///   * the process must belong to the current user — checked on the
///     caller's snapshot AND re-read from the kernel at signal time;
///   * the pid must still be the confirmed process (start time
///     re-read and compared, so a recycled pid can't take the signal).
/// Signals are kill(2) directly — never a shell.
#[cfg(target_os = "macos")]
#[tauri::command]
fn terminate_process(state: State<'_, AppState>, pid: i32, start_epoch: u64, force: bool) -> String {
    let result = |case: &str, message: &str| {
        serde_json::json!({ "result": case, "message": message }).to_string()
    };
    if pid <= 1 {
        return result(
            "refused",
            "Pulse never signals launchd (pid 1) — it manages every other process on this Mac.",
        );
    }
    if pid == std::process::id() as i32 {
        return result(
            "refused",
            "That's Pulse itself — quit Pulse from its own menu instead.",
        );
    }
    // Ownership + identity come from a fresh collector snapshot
    // FIRST, exactly as Swift's ProcessEngine.terminate orders it
    // (snapshot owner check, then a kernel re-read). proc_pidinfo is
    // denied for other users' processes on current macOS, so asking
    // it first would misreport a live system process as "already
    // exited" instead of "not permitted".
    let snapshot = {
        let mut collector = pulse_processes::Collector::new();
        collector.collect().into_iter().find(|p| p.pid == pid)
    };
    let Some(snapshot) = snapshot else {
        // Outside the readable snapshot set: either gone, or a
        // process Pulse cannot measure (on current macOS that is
        // every other user's process, root's included). kinfo can
        // still see those, and a live foreign process is "not
        // permitted", not "already exited" — the safeguard outcome
        // (never signalled) is identical either way.
        return match pulse_processes::pid_kinfo(pid) {
            Some((_, owner, _)) if owner != unsafe { libc::getuid() } => result(
                "notPermitted",
                "Not permitted — this process belongs to the system or another user, so macOS won't let Pulse signal it.",
            ),
            _ => result("noSuchProcess", "The process already exited."),
        };
    };
    if snapshot.uid != unsafe { libc::getuid() } {
        return result(
            "notPermitted",
            "Not permitted — this process belongs to the system or another user, so macOS won't let Pulse signal it.",
        );
    }
    if start_epoch != 0 && (snapshot.start_epoch as i64 - start_epoch as i64).abs() > 1 {
        return result("noSuchProcess", "The process already exited.");
    }
    // Kernel re-read at signal time (Swift re-reads proc_bsdinfo and
    // compares owner + start again, so a recycled pid can't take the
    // signal). For a process we own the re-read answers; if it does
    // not, kinfo decides whether the pid still exists at all.
    match pulse_processes::pid_uid_start(pid) {
        Some((uid_now, start_now)) => {
            if uid_now != unsafe { libc::getuid() } {
                return result(
                    "notPermitted",
                    "Not permitted — this process belongs to the system or another user, so macOS won't let Pulse signal it.",
                );
            }
            if (start_now as i64 - snapshot.start_epoch as i64).abs() > 1 {
                return result("noSuchProcess", "The process already exited.");
            }
        }
        None => {
            if pulse_processes::pid_kinfo(pid).is_none() {
                return result("noSuchProcess", "The process already exited.");
            }
        }
    }
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        state.event_log.lock().unwrap().post(
            "process",
            &format!(
                "{} signal sent to {} (pid {})",
                if force { "Force quit (SIGKILL)" } else { "Quit (SIGTERM)" },
                snapshot.name,
                pid
            ),
            now_epoch_f(),
        );
        return result(
            "signalled",
            if force { "Force quit signal sent." } else { "Quit signal sent." },
        );
    }
    let errno = unsafe { *libc::__error() };
    if errno == libc::EPERM {
        result(
            "notPermitted",
            "Not permitted — this process belongs to the system or another user, so macOS won't let Pulse signal it.",
        )
    } else if errno == libc::ESRCH {
        result("noSuchProcess", "The process already exited.")
    } else {
        let desc = unsafe {
            let p = libc::strerror(errno);
            if p.is_null() {
                format!("errno {errno}")
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        result(
            "failed",
            &format!("The signal couldn't be delivered: {desc}."),
        )
    }
}

#[cfg(target_os = "windows")]
#[tauri::command]
fn terminate_process(state: State<'_, AppState>, pid: i32, start_epoch: u64, force: bool) -> String {
    let result = |case: &str, message: &str| {
        serde_json::json!({ "result": case, "message": message }).to_string()
    };
    let name = state
        .top_processes
        .lock()
        .unwrap()
        .iter()
        .find(|p| p.pid == pid)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| format!("pid {pid}"));
    match pulse_processes::terminate_windows_pid(pid, start_epoch) {
        Ok(()) => {
            state.event_log.lock().unwrap().post(
                "process",
                &format!(
                    "{} sent to {} (pid {})",
                    if force { "Force quit" } else { "Terminate" },
                    name,
                    pid
                ),
                now_epoch_f(),
            );
            result("signalled", "Process terminated.")
        }
        Err((code, msg)) => result(&code, &msg),
    }
}

#[tauri::command]
async fn get_startup() -> String {
    tauri::async_runtime::spawn_blocking(|| startup::inventory_json(&home()))
        .await
        .unwrap_or_else(|_| "[]".into())
}

#[tauri::command]
fn get_fleet(state: State<'_, AppState>) -> String {
    let peers = match state.fleet.lock().unwrap().as_ref() {
        Some(f) => f.peers_json(),
        None => "[]".to_string(),
    };
    let (cpu, memfree) = {
        let ring = state.ring.lock().unwrap();
        match ring.back() {
            Some(s) => (s.cpu_fraction(), s.mem_free_fraction()),
            None => (0.0, 0.0),
        }
    };
    serde_json::json!({
        "peers": serde_json::from_str::<serde_json::Value>(&peers).unwrap_or_default(),
        "this_mac": {
            "name": shim::computer_name(),
            "cpu_fraction": cpu,
            "mem_free_fraction": memfree,
            "processes": *state.proc_count.lock().unwrap(),
        }
    })
    .to_string()
}

#[tauri::command]
fn get_insights(state: State<'_, AppState>) -> String {
    state.last_insights_json.lock().unwrap().clone()
}

#[tauri::command]
fn get_history(state: State<'_, AppState>) -> String {
    let events = state.history.recent_events_json(200);
    let log = state.event_log.lock().unwrap().to_json();
    format!("{{\"events\":{},\"log\":{}}}", events, log)
}

/// Disk health (disk_health.rs, Beszel item 2): the cached
/// S.M.A.R.T. snapshot per physical disk. Re-collects in the
/// background when the cache is stale (hourly cadence); this call
/// returns whatever is cached. Frontend wiring is out of scope —
/// the command exists so Settings / a future disk card can call it.
#[tauri::command]
fn get_disk_health(app: AppHandle, state: State<'_, AppState>) -> String {
    if disk_check_due(&state) {
        trigger_disk_check(&app);
    }
    let disks = state.disk_health.lock().unwrap();
    serde_json::to_string(&*disks).unwrap_or_else(|_| "[]".to_string())
}

#[tauri::command]
fn get_system_profile() -> String {
    let profile = system_info::read_system_profile();
    serde_json::to_string(&profile).unwrap_or_else(|_| "{}".to_string())
}

#[tauri::command]
fn get_metric_history(state: State<'_, AppState>, range: String) -> String {
    let res = state.metric_history.query_range(&range, now_epoch() as i64);
    serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string())
}

#[tauri::command]
fn get_storage_overview(app: AppHandle, state: State<'_, AppState>) -> String {
    if disk_check_due(&state) {
        trigger_disk_check(&app);
    }
    let disks = state.disk_health.lock().unwrap().clone();
    let volumes = system_info::read_volumes();
    serde_json::json!({
        "disks": disks,
        "volumes": volumes,
    })
    .to_string()
}

#[tauri::command]
async fn refresh_disk_health(app: AppHandle) -> String {
    let app2 = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        *state.last_disk_check.lock().unwrap() = Some(Instant::now());
        collect_disk_health(&app2);
    })
    .await;
    let state = app.state::<AppState>();
    let disks = state.disk_health.lock().unwrap().clone();
    let volumes = system_info::read_volumes();
    serde_json::json!({
        "disks": disks,
        "volumes": volumes,
    })
    .to_string()
}

#[tauri::command]
async fn force_refresh_engines(state: State<'_, AppState>) -> Result<String, String> {
    let (statuses, json) = tauri::async_runtime::spawn_blocking(poll_engines_once)
        .await
        .map_err(|e| format!("engine poll failed: {e}"))?;
    let facts: Vec<monitors::EngineFact> = statuses.iter().map(engine_fact).collect();
    *state.engines_json.lock().unwrap() = json.clone();
    *state.engines.lock().unwrap() = facts;
    Ok(json)
}

#[tauri::command]
async fn benchmark_ollama(state: State<'_, AppState>, model: String) -> Result<String, String> {
    let model = model.trim().to_string();
    if model.is_empty() || model.len() > 256 || model.bytes().any(|b| b < 0x20) {
        return Err("Invalid model name.".into());
    }
    let m_clone = model.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        pulse_ai::engines::measure_ollama_generation(
            "127.0.0.1",
            &m_clone,
            "Count from 1 to 20 separated by commas, no commentary.",
            48,
        )
    })
    .await
    .map_err(|e| format!("benchmark join error: {e}"))??;
    state.event_log.lock().unwrap().post(
        "ai",
        &format!(
            "Benchmarked {} — {:.1} tok/s (TTFT {:.2}s, {} tokens)",
            res.model, res.ground_truth_tps, res.first_token_latency_s, res.eval_count
        ),
        now_epoch_f(),
    );
    Ok(res.to_json())
}

#[tauri::command]
async fn unload_ollama_model(state: State<'_, AppState>, model: String) -> Result<String, String> {
    let model = model.trim().to_string();
    if model.is_empty() || model.len() > 256 || model.bytes().any(|b| b < 0x20) {
        return Err("Invalid model name.".into());
    }
    let m_clone = model.clone();
    tauri::async_runtime::spawn_blocking(move || {
        pulse_ai::engines::unload_ollama_model("127.0.0.1", &m_clone)
    })
    .await
    .map_err(|e| format!("unload join error: {e}"))??;
    state.event_log.lock().unwrap().post(
        "ai",
        &format!("Unloaded Ollama model {} to reclaim memory.", model),
        now_epoch_f(),
    );
    // Refresh engine cache immediately so the UI reflects freed memory right away.
    let (statuses, json) = tauri::async_runtime::spawn_blocking(poll_engines_once)
        .await
        .map_err(|e| format!("engine poll failed: {e}"))?;
    let facts: Vec<monitors::EngineFact> = statuses.iter().map(engine_fact).collect();
    *state.engines_json.lock().unwrap() = json.clone();
    *state.engines.lock().unwrap() = facts;
    Ok(json)
}

#[tauri::command]
fn reveal_in_finder(path: String) -> Result<bool, String> {
    let p = std::path::Path::new(path.trim());
    if !p.is_absolute() || !p.exists() {
        return Err("Path does not exist on disk.".into());
    }
    let canon = p.canonicalize().map_err(|e| e.to_string())?;
    let s = canon.to_string_lossy().into_owned();
    Ok(shim::reveal_in_finder(&s))
}

#[tauri::command]
fn export_diagnostics(state: State<'_, AppState>) -> String {
    let profile = system_info::read_system_profile();
    let latest = state.ring.lock().unwrap().back().copied();
    let engines: serde_json::Value = serde_json::from_str(&state.engines_json.lock().unwrap())
        .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()));
    let disks = state.disk_health.lock().unwrap().clone();
    let volumes = system_info::read_volumes();
    let insights: serde_json::Value =
        serde_json::from_str(&state.last_insights_json.lock().unwrap())
            .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()));
    let peer_count = state
        .fleet
        .lock()
        .unwrap()
        .as_ref()
        .map(|f| f.peer_count())
        .unwrap_or(0);
    serde_json::to_string_pretty(&serde_json::json!({
        "generated_at": monitors::iso8601(now_epoch_f()),
        "app": { "name": "Pulse AI", "version": env!("CARGO_PKG_VERSION") },
        "system": profile,
        "telemetry": latest.map(|s| serde_json::json!({
            "cpu_util": s.cpu_util,
            "gpu_util": s.gpu_util,
            "gpu_w": s.gpu_w,
            "mem_used_bytes": s.mem_used,
            "mem_total_bytes": s.mem_total,
            "mem_pressure": monitors::pressure_label(s.mem_pressure),
            "swap_used_bytes": s.swap_used,
            "thermal": monitors::thermal_label(s.thermal),
            "temp_max_c": s.temp_max,
        })),
        "engines": engines,
        "disks": disks,
        "volumes": volumes,
        "fleet_peers": peer_count,
        "insights": insights,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

/// Processes is a section of the main window (as in the Swift
/// build); this command remains for the topbar button — it brings
/// the main window forward and navigates.
#[tauri::command]
async fn open_processes(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        win.set_focus().map_err(|e| e.to_string())?;
    }
    let _ = app.emit("navigate", serde_json::json!({ "section": "processes" }));
    Ok(())
}

// ---------------------------------------------------------------------------
// Settings commands (journal semantics per ChangeJournal.swift)
// ---------------------------------------------------------------------------

fn settings_and_journal(state: &AppState) -> String {
    let settings = state.settings.lock().unwrap().to_json();
    let journal = state.journal.lock().unwrap().to_json();
    format!("{{\"settings\":{},\"journal\":{}}}", settings, journal)
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> String {
    settings_and_journal(&state)
}

fn appearance_label(raw: &str) -> &'static str {
    match raw {
        "light" => "Light",
        "dark" => "Dark",
        _ => "System",
    }
}

fn normalize_appearance(raw: &str) -> &'static str {
    match raw {
        "light" => "light",
        "dark" => "dark",
        _ => "system",
    }
}

fn normalize_sampling(interval: f64) -> f64 {
    if !interval.is_finite() {
        return 1.0;
    }
    match interval.round() as i64 {
        2 => 2.0,
        5 => 5.0,
        _ => 1.0,
    }
}

fn normalize_cpu_threshold(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.9;
    }
    ((value.clamp(0.5, 1.0) * 20.0).round()) / 20.0
}

#[tauri::command]
fn set_appearance(app: AppHandle, state: State<'_, AppState>, mode: String) -> String {
    let mode = normalize_appearance(&mode).to_string();
    let old = state.settings.lock().unwrap().appearance_mode.clone();
    if old != mode {
        state.settings.lock().unwrap().set_appearance_mode(&mode);
        state.journal.lock().unwrap().record(
            "Appearance changed",
            &format!(
                "{} → {}",
                appearance_label(&old),
                appearance_label(&mode)
            ),
            Some(settings::KEY_APPEARANCE),
            Some(&old),
            Some(&mode),
        );
        let _ = app.emit("theme", mode);
    }
    settings_and_journal(&state)
}

#[tauri::command]
fn set_sampling(app: AppHandle, state: State<'_, AppState>, interval: f64) -> String {
    let interval = normalize_sampling(interval);
    let old = state.settings.lock().unwrap().sampling_interval;
    if (old - interval).abs() > f64::EPSILON {
        state.settings.lock().unwrap().set_sampling_interval(interval);
        state.journal.lock().unwrap().record(
            "Sampling interval changed",
            &format!("Every {}s → every {}s", old as i64, interval as i64),
            Some(settings::KEY_SAMPLING),
            Some(&settings::swift_double_string(old)),
            Some(&settings::swift_double_string(interval)),
        );
        // Re-apply the visible cadence under the new rate.
        state.invalidate_cadence();
        reconcile_cadence(&app);
    }
    settings_and_journal(&state)
}

#[tauri::command]
fn set_pressure_alert(state: State<'_, AppState>, enabled: bool) -> String {
    state
        .settings
        .lock()
        .unwrap()
        .set_pressure_alert_enabled(enabled);
    // Swift: flipping the toggle asks for notification authorization
    // while the user is looking at the setting it belongs to.
    state.alerts.lock().unwrap().alert_settings_changed();
    settings_and_journal(&state)
}

#[tauri::command]
fn apply_cpu_threshold(state: State<'_, AppState>, value: f64) -> String {
    let value = normalize_cpu_threshold(value);
    let old = state.settings.lock().unwrap().cpu_alert_threshold;
    if (old - value).abs() > f64::EPSILON {
        state.settings.lock().unwrap().set_cpu_alert_threshold(value);
        state.journal.lock().unwrap().record(
            "CPU alert threshold changed",
            &format!(
                "{} → {}",
                monitors::fmt_percent(old),
                monitors::fmt_percent(value)
            ),
            Some(settings::KEY_CPU_THRESHOLD),
            Some(&settings::swift_double_string(old)),
            Some(&settings::swift_double_string(value)),
        );
        state.alerts.lock().unwrap().alert_settings_changed();
    }
    settings_and_journal(&state)
}

#[tauri::command]
fn set_live_dock(app: AppHandle, state: State<'_, AppState>, enabled: bool) -> String {
    state.settings.lock().unwrap().set_live_dock_icon(enabled);
    shim::dock_set_enabled(enabled);
    #[cfg(target_os = "windows")]
    if !enabled {
        reset_windows_icon(&app);
    } else {
        *WIN_ICON_QUANT.lock().unwrap() = (-1, -999, -1, -1);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &app;
    settings_and_journal(&state)
}

#[tauri::command]
fn journal_undo(app: AppHandle, state: State<'_, AppState>, id: String) -> String {
    let note = {
        let mut settings = state.settings.lock().unwrap();
        let mut journal = state.journal.lock().unwrap();
        journal.undo(&id, &mut settings)
    };
    // Re-apply side effects of whatever was restored.
    state.invalidate_cadence();
    reconcile_cadence(&app);
    let mode = state.settings.lock().unwrap().appearance_mode.clone();
    let _ = app.emit("theme", mode);
    let dock = state.settings.lock().unwrap().live_dock_icon;
    shim::dock_set_enabled(dock);
    format!(
        "{{\"note\":{},\"settings\":{},\"journal\":{}}}",
        serde_json::Value::String(note),
        state.settings.lock().unwrap().to_json(),
        state.journal.lock().unwrap().to_json()
    )
}

#[tauri::command]
fn alert_settings_changed(state: State<'_, AppState>) {
    state.alerts.lock().unwrap().alert_settings_changed();
}

// ---------------------------------------------------------------------------
// Licensing (pulse-licensing; production keychain service — KC_SERVICE)
// ---------------------------------------------------------------------------

fn license_status_json() -> String {
    if pulse_licensing::is_microsoft_store_packaged() {
        return serde_json::json!({
            "state": "active",
            "source": "microsoft-store",
            "serial_id": "Microsoft Store",
            "bound": false,
            "machine": pulse_licensing::machine_id(),
            "issued_at": 0,
            "expires": serde_json::Value::Null,
        })
        .to_string();
    }
    match pulse_licensing::keychain::load(KC_SERVICE, KC_ACCOUNT) {
        None => "{\"state\":\"unactivated\"}".to_string(),
        Some(bytes) => {
            let serial = String::from_utf8_lossy(&bytes).into_owned();
            let verifier = pulse_licensing::Verifier::production();
            match verifier.verify(&serial, &pulse_licensing::machine_id(), now_epoch()) {
                Ok(p) => serde_json::json!({
                    "state": "active",
                    "serial_id": p.serial_id_string(),
                    "bound": p.machine_uuid.is_some(),
                    "machine": p.machine_uuid_string(),
                    "issued_at": p.issued_at,
                    "expires": p.expiry, // null = perpetual
                })
                .to_string(),
                Err(e) => serde_json::json!({
                    "state": "invalid",
                    "error": e.as_str(),
                })
                .to_string(),
            }
        }
    }
}

#[tauri::command]
fn license_status() -> String {
    license_status_json()
}

fn activate_serial(serial: &str) -> String {
    let serial = serial.trim().to_string();
    let verifier = pulse_licensing::Verifier::production();
    match verifier.verify(&serial, &pulse_licensing::machine_id(), now_epoch()) {
        Ok(_) => match pulse_licensing::keychain::store(KC_SERVICE, KC_ACCOUNT, serial.as_bytes()) {
            Ok(()) => license_status_json(),
            Err(code) => serde_json::json!({
                "state": "error",
                "error": format!("keychain store failed (OSStatus {code})"),
            })
            .to_string(),
        },
        Err(e) => serde_json::json!({
            "state": "invalid",
            "error": e.as_str(),
        })
        .to_string(),
    }
}

#[tauri::command]
fn license_activate(state: State<'_, AppState>, serial: String) -> String {
    let out = activate_serial(&serial);
    // ChangeJournal: licensing changes are recorded like settings
    // changes (no undo — a serial is re-entered, not reverted).
    let parsed: serde_json::Value =
        serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
    if parsed.get("state").and_then(|v| v.as_str()) == Some("active") {
        let sid = parsed
            .get("serial_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        state.journal.lock().unwrap().record(
            "License activated",
            &format!("Serial {sid} verified and stored in the keychain."),
            None,
            None,
            None,
        );
    }
    out
}

#[tauri::command]
fn license_deactivate(state: State<'_, AppState>) -> String {
    let had = pulse_licensing::keychain::load(KC_SERVICE, KC_ACCOUNT).is_some();
    let _ = pulse_licensing::keychain::delete(KC_SERVICE, KC_ACCOUNT);
    if had {
        state.journal.lock().unwrap().record(
            "License deactivated",
            "Stored serial removed from the keychain.",
            None,
            None,
            None,
        );
    }
    license_status_json()
}

// ---------------------------------------------------------------------------
// App wiring
// ---------------------------------------------------------------------------

fn show_and_navigate(app: &AppHandle, section: &str) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
    let _ = app.emit("navigate", serde_json::json!({ "section": section }));
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let header = MenuItem::with_id(app, "tray-header", "Pulse AI — Live Telemetry", false, None::<&str>)?;
    let cpu = MenuItem::with_id(app, "tray-cpu", "CPU: —", false, None::<&str>)?;
    let mem = MenuItem::with_id(app, "tray-mem", "Memory: —", false, None::<&str>)?;
    let thermal = MenuItem::with_id(app, "tray-thermal", "Thermal: —", false, None::<&str>)?;
    let gpu = MenuItem::with_id(app, "tray-gpu", "GPU: —", false, None::<&str>)?;
    let top = MenuItem::with_id(app, "tray-top", "Top process: —", false, None::<&str>)?;
    let tps = MenuItem::with_id(app, "tray-tps", "Inference: idle", false, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let open = MenuItem::with_id(app, "tray-open", "Open Overview", true, None::<&str>)?;
    let nav_ai = MenuItem::with_id(app, "tray-cockpit", "AI Cockpit", true, None::<&str>)?;
    let nav_hist = MenuItem::with_id(app, "tray-history", "History & Trends", true, None::<&str>)?;
    let nav_proc = MenuItem::with_id(app, "tray-processes", "Processes", true, None::<&str>)?;
    let nav_sys = MenuItem::with_id(app, "tray-system", "Storage & Sensors", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit Pulse AI", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &header, &cpu, &mem, &thermal, &gpu, &top, &tps, &sep1, &open, &nav_ai, &nav_hist,
            &nav_proc, &nav_sys, &sep2, &quit,
        ],
    )?;
    let state = app.state::<AppState>();
    *state.tray.lock().unwrap() = Some(TrayHandles {
        cpu,
        mem,
        thermal,
        gpu,
        top,
        tps,
    });
    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray-open" => show_and_navigate(app, "overview"),
            "tray-cockpit" => show_and_navigate(app, "cockpit"),
            "tray-history" => show_and_navigate(app, "history"),
            "tray-processes" => show_and_navigate(app, "processes"),
            "tray-system" => show_and_navigate(app, "system"),
            "tray-quit" => {
                app.exit(0);
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn main() {
    let dir = runtime_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let initial_thermal = shim::thermal_state();
    let state = AppState {
        cmd_tx: Mutex::new(None),
        collector: Mutex::new(pulse_processes::Collector::new()),
        net_sampler: Mutex::new(system_info::NetworkSampler::new()),
        #[cfg(unix)]
        daemon_child: Mutex::new(None),
        #[cfg(unix)]
        daemon_spawned_by_us: AtomicBool::new(false),
        ui_hidden: AtomicBool::new(false),
        applied_hidden: Mutex::new(None),
        gate: Mutex::new(PushGate {
            buffering: false,
            backlog: VecDeque::new(),
            last_push: None,
        }),
        settings: Mutex::new(Settings::load()),
        journal: Mutex::new(Journal::load(&runtime_dir())),
        history: HistoryStore::new(runtime_dir()),
        metric_history: MetricHistory::new(&runtime_dir()),
        disk_health: Mutex::new(Vec::new()),
        last_disk_check: Mutex::new(None),
        event_log: Mutex::new(EventLog::default()),
        alerts: Mutex::new(AlertEngine::new(1)),
        insights: Mutex::new(InsightEngine::default()),
        ring: Mutex::new(VecDeque::new()),
        thermal: AtomicI64::new(initial_thermal),
        last_thermal: AtomicI64::new(initial_thermal),
        last_pressure: Mutex::new(0),
        swap_was_in_use: AtomicBool::new(false),
        engines: Mutex::new(Vec::new()),
        engines_json: Mutex::new(String::new()),
        top_processes: Mutex::new(Vec::new()),
        proc_count: Mutex::new(0),
        fleet: Mutex::new(None),
        tray: Mutex::new(None),
        last_insights_json: Mutex::new("[]".to_string()),
        last_surface: Mutex::new(None),
        restore_poke: AtomicI64::new(0),
        verdict_cache: Mutex::new(HashMap::new()),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            set_presentation,
            get_engines,
            get_inventory,
            get_processes,
            get_top_processes,
            get_verdict,
            terminate_process,
            get_startup,
            get_fleet,
            get_insights,
            get_history,
            get_disk_health,
            get_system_profile,
            get_metric_history,
            get_storage_overview,
            refresh_disk_health,
            force_refresh_engines,
            benchmark_ollama,
            unload_ollama_model,
            reveal_in_finder,
            export_diagnostics,
            open_processes,
            get_settings,
            set_appearance,
            set_sampling,
            set_pressure_alert,
            apply_cpu_threshold,
            set_live_dock,
            journal_undo,
            alert_settings_changed,
            license_status,
            license_activate,
            license_deactivate,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            {
                let state = handle.state::<AppState>();
                #[cfg(unix)]
                ensure_daemon(&state);
                // Fleet: advertise + browse from launch (Swift
                // starts FleetDiscovery with the other services).
                let instance_id = settings::fleet_instance_id(&runtime_dir());
                *state.fleet.lock().unwrap() = Some(fleet::Fleet::start(instance_id));
                // Live Dock tile if the setting is on.
                if state.settings.lock().unwrap().live_dock_icon {
                    shim::dock_set_enabled(true);
                }
            }
            if let Err(e) = build_tray(&handle) {
                eprintln!("[pulse-app] tray build failed: {e}");
            }
            let sampler_handle = handle.clone();
            #[cfg(unix)]
            std::thread::spawn(move || socket_loop(sampler_handle));
            #[cfg(target_os = "windows")]
            std::thread::spawn(move || windows_sampler_loop(sampler_handle));
            let engine_handle = handle.clone();
            std::thread::spawn(move || engine_thread(engine_handle));
            let watchdog = handle.clone();
            std::thread::spawn(move || watchdog_thread(watchdog));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Pulse AI");

    let handle = app.handle().clone();
    app.run(move |_, event| {
        if let RunEvent::Exit = event {
            let state = handle.state::<AppState>();
            // Park the sampler (near-zero cost) and, if we spawned the
            // daemon, take it with us — nothing outlives the app.
            state.send_cmd("cmd pause");
            #[cfg(unix)]
            if state.daemon_spawned_by_us.load(Ordering::SeqCst) {
                if let Some(mut child) = state.daemon_child.lock().unwrap().take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            let _ = &state;
        }
    });
}

// Keep Arc referenced (state graph clarity); harmless if unused.
#[allow(dead_code)]
type Shared<T> = Arc<T>;

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn extract_temp_max_finds_hottest_die_sensor() {
        let v = serde_json::json!({
            "temps": { "tdie0": 42.14, "tdie1": 58.67, "tdie2": 51.0 }
        });
        assert_eq!(extract_temp_max(&v), Some(58.7));
        assert_eq!(extract_temp_max(&serde_json::json!({})), None);
        assert_eq!(extract_temp_max(&serde_json::json!({ "temps": {} })), None);
    }

    #[test]
    fn input_normalizers_reject_invalid_values() {
        assert_eq!(normalize_appearance("dark"), "dark");
        assert_eq!(normalize_appearance("light"), "light");
        assert_eq!(normalize_appearance("evil<script>"), "system");

        assert_eq!(normalize_sampling(1.0), 1.0);
        assert_eq!(normalize_sampling(2.0), 2.0);
        assert_eq!(normalize_sampling(5.0), 5.0);
        assert_eq!(normalize_sampling(0.0), 1.0);
        assert_eq!(normalize_sampling(-99.0), 1.0);
        assert_eq!(normalize_sampling(f64::NAN), 1.0);

        assert!((normalize_cpu_threshold(0.85) - 0.85).abs() < 1e-9);
        assert!((normalize_cpu_threshold(0.1) - 0.5).abs() < 1e-9);
        assert!((normalize_cpu_threshold(9.9) - 1.0).abs() < 1e-9);
        assert!((normalize_cpu_threshold(f64::NAN) - 0.9).abs() < 1e-9);
    }
}
