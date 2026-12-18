//! pulse-processes — Cross-platform process snapshot, per-process CPU,
//! genealogy, and code-signing verdicts (macOS Security.framework +
//! Apple Silicon Mach timebase; Windows Toolhelp32 + Authenticode).

#[cfg(target_os = "macos")]
pub mod signing;
#[cfg(target_os = "macos")]
pub mod verdict;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    pub path: Option<String>,
    pub cpu_percent: f64,
    pub resident_bytes: u64,
    pub lifetime_cpu_seconds: f64,
    pub user_cpu_seconds: f64,
    pub system_cpu_seconds: f64,
    pub thread_count: i32,
    pub uid: u32,
    pub user: String,
    pub start_epoch: u64,
}

impl ProcInfo {
    pub fn to_json(&self) -> String {
        let path = match &self.path {
            Some(p) => format!("\"{}\"", crate::json_esc(p)),
            None => "null".to_string(),
        };
        format!(
            "{{\"pid\":{},\"ppid\":{},\"name\":\"{}\",\"path\":{},\"cpu_percent\":{:.2},\"resident_bytes\":{},\"lifetime_cpu_seconds\":{:.3},\"user_cpu_seconds\":{:.3},\"system_cpu_seconds\":{:.3},\"thread_count\":{},\"uid\":{},\"user\":\"{}\",\"start_epoch\":{}}}",
            self.pid,
            self.ppid,
            crate::json_esc(&self.name),
            path,
            self.cpu_percent,
            self.resident_bytes,
            self.lifetime_cpu_seconds,
            self.user_cpu_seconds,
            self.system_cpu_seconds,
            self.thread_count,
            self.uid,
            crate::json_esc(&self.user),
            self.start_epoch,
        )
    }
}

pub fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The inspector's "what launched it" chain, built from a collector
/// snapshot list ONLY. Entries are (pid, ppid, name), self first.
pub fn ancestry_from(snapshots: &[ProcInfo], pid: i32) -> Vec<(i32, i32, String)> {
    let by_pid: std::collections::HashMap<i32, &ProcInfo> =
        snapshots.iter().map(|p| (p.pid, p)).collect();
    let mut chain = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = by_pid.get(&pid).copied();
    while let Some(node) = current {
        if !seen.insert(node.pid) {
            break;
        }
        chain.push((node.pid, node.ppid, node.name.clone()));
        if node.ppid <= 0 || node.ppid == node.pid {
            break;
        }
        current = by_pid.get(&node.ppid).copied();
    }
    chain
}
