//! pulse-telemetry — Cross-platform native telemetry core for Pulse AI
//! (Apple Silicon IOReport/IOHID/Mach on macOS; Win32/NT/NVML on Windows).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

/// Detailed physical memory breakdown.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemBreakdown {
    pub active_bytes: u64,
    pub wired_bytes: u64,
    pub compressed_bytes: u64,
    pub inactive_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// Which Energy Model channels sum into each reported power figure (macOS).
#[derive(Clone, Debug)]
pub struct PowerMap {
    pub gpu: Vec<String>,
    pub cpu: Vec<String>,
    pub dram: Vec<String>,
    pub ane: Vec<String>,
}

impl Default for PowerMap {
    fn default() -> Self {
        PowerMap {
            gpu: vec!["GPU Energy".to_string()],
            cpu: vec!["CPU Energy".to_string()],
            dram: vec!["DRAM0".to_string()],
            ane: vec!["ANE0".to_string()],
        }
    }
}

/// Joules per raw unit for an energy channel's unit label.
pub fn energy_scale_j(unit: &str) -> Option<f64> {
    match unit {
        "mJ" => Some(1e-3),
        "uJ" => Some(1e-6),
        "nJ" => Some(1e-9),
        "J" => Some(1.0),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub timestamp: u64,
    pub dt_s: f64,
    pub cpu_util: Option<f64>,
    pub gpu_util: Option<f64>,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub dram_w: Option<f64>,
    pub ane_w: Option<f64>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub temps: Vec<(String, f64)>,
}

fn fmt_opt(v: Option<f64>, prec: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", prec, x),
        _ => "null".to_string(),
    }
}

pub fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

impl Sample {
    pub fn to_json(&self) -> String {
        let mut temps = String::new();
        for (i, (n, v)) in self.temps.iter().enumerate() {
            if i > 0 {
                temps.push(',');
            }
            temps.push_str(&format!("\"{}\":{:.2}", json_escape(n), v));
        }
        format!(
            "{{\"timestamp\":{},\"cpu_util\":{},\"gpu_util\":{},\"gpu_w\":{},\"cpu_w\":{},\"dram_w\":{},\"ane_w\":{},\"mem_used\":{},\"mem_total\":{},\"temps\":{{{}}}}}",
            self.timestamp,
            fmt_opt(self.cpu_util, 1),
            fmt_opt(self.gpu_util, 2),
            fmt_opt(self.gpu_w, 3),
            fmt_opt(self.cpu_w, 3),
            fmt_opt(self.dram_w, 3),
            fmt_opt(self.ane_w, 3),
            self.mem_used,
            self.mem_total,
            temps
        )
    }
}
