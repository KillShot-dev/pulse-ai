//! Windows native telemetry backend for `pulse-telemetry`.
//!
//! Uses direct Win32 / NT / NVML FFI with zero external crates and zero
//! subprocess spawning:
//!   - CPU utilisation: `GetSystemTimes` kernel/user/idle deltas
//!   - Memory breakdown: `GlobalMemoryStatusEx` + `K32GetPerformanceInfo`
//!   - GPU utilisation, power (W), & die temp (°C): dynamic `nvml.dll`
//!     (NVIDIA Management Library) when present; honest `None` when
//!     no NVIDIA driver is installed (never fabricated).

use std::ffi::{c_char, c_void};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{MemBreakdown, PowerMap, Sample};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn as_u64(self) -> u64 {
        ((self.high as u64) << 32) | (self.low as u64)
    }
}

#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

#[repr(C)]
#[derive(Default)]
struct PerformanceInformation {
    cb: u32,
    commit_total: usize,
    commit_limit: usize,
    commit_peak: usize,
    physical_total: usize,
    physical_available: usize,
    system_cache: usize,
    kernel_total: usize,
    kernel_paged: usize,
    kernel_nonpaged: usize,
    page_size: usize,
    handle_count: u32,
    process_count: u32,
    thread_count: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
    fn K32GetPerformanceInfo(info: *mut PerformanceInformation, cb: u32) -> i32;
    fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
}

/// (user, system_active, idle, nice=0) ticks in 100ns units.
pub fn cpu_ticks() -> Option<(u64, u64, u64, u64)> {
    let mut idle = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let idle_u = idle.as_u64();
    let kernel_u = kernel.as_u64();
    let user_u = user.as_u64();
    // On Windows, kernel time includes idle time.
    let sys_active = kernel_u.saturating_sub(idle_u);
    Some((user_u, sys_active, idle_u, 0))
}

pub fn mem_breakdown() -> Option<MemBreakdown> {
    let mut ms = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) } == 0 {
        return None;
    }
    let total = ms.total_phys;
    let avail = ms.avail_phys;
    let used = total.saturating_sub(avail);

    let mut pi = PerformanceInformation {
        cb: std::mem::size_of::<PerformanceInformation>() as u32,
        ..Default::default()
    };
    let (wired_bytes, inactive_bytes) = if unsafe {
        K32GetPerformanceInfo(&mut pi, std::mem::size_of::<PerformanceInformation>() as u32)
    } != 0
    {
        let ps = pi.page_size as u64;
        let wired = (pi.kernel_nonpaged as u64 + pi.kernel_paged as u64).saturating_mul(ps);
        let cache = (pi.system_cache as u64).saturating_mul(ps);
        (wired.min(used), cache.min(avail))
    } else {
        (0, 0)
    };
    let active_bytes = used.saturating_sub(wired_bytes);
    let free_bytes = avail.saturating_sub(inactive_bytes);

    Some(MemBreakdown {
        active_bytes,
        wired_bytes,
        compressed_bytes: 0,
        inactive_bytes,
        free_bytes,
        used_bytes: used,
        total_bytes: total,
    })
}

pub fn mem_info() -> Option<(u64, u64)> {
    let b = mem_breakdown()?;
    Some((b.used_bytes, b.total_bytes))
}

/// Page-file (swap equivalent) usage: (used_bytes, total_bytes).
pub fn pagefile_usage() -> (u64, u64) {
    let mut ms = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) } == 0 {
        return (0, 0);
    }
    // Commit limit minus physical RAM approximates swap/pagefile capacity.
    let swap_total = ms.total_page_file.saturating_sub(ms.total_phys);
    let commit_used = ms.total_page_file.saturating_sub(ms.avail_page_file);
    let phys_used = ms.total_phys.saturating_sub(ms.avail_phys);
    let swap_used = commit_used.saturating_sub(phys_used).min(swap_total);
    (swap_used, swap_total)
}

// ---------------------------------------------------------------------------
// Dynamic NVML (NVIDIA GPU utilization, power in watts, die temperature)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

type NvmlInit = unsafe extern "C" fn() -> i32;
type NvmlShutdown = unsafe extern "C" fn() -> i32;
type NvmlDeviceGetCount = unsafe extern "C" fn(*mut u32) -> i32;
type NvmlDeviceGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlDeviceGetName = unsafe extern "C" fn(*mut c_void, *mut c_char, u32) -> i32;
type NvmlDeviceGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type NvmlDeviceGetPower = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type NvmlDeviceGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

struct Nvml {
    shutdown: Option<NvmlShutdown>,
    get_util: NvmlDeviceGetUtil,
    get_power: Option<NvmlDeviceGetPower>,
    get_temp: Option<NvmlDeviceGetTemp>,
    devices: Vec<(String, *mut c_void)>,
}

// NVML device handles are process-global opaque pointers safe to call from the sampler thread.
unsafe impl Send for Nvml {}

impl Nvml {
    fn load() -> Option<Nvml> {
        unsafe {
            let mut h = LoadLibraryA(c"nvml.dll".as_ptr());
            if h.is_null() {
                h = LoadLibraryA(c"C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll".as_ptr());
            }
            if h.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| -> *mut c_void { GetProcAddress(h, name.as_ptr()) };
            let init_p = sym(c"nvmlInit_v2");
            let count_p = sym(c"nvmlDeviceGetCount_v2");
            let handle_p = sym(c"nvmlDeviceGetHandleByIndex_v2");
            let util_p = sym(c"nvmlDeviceGetUtilizationRates");
            if init_p.is_null() || count_p.is_null() || handle_p.is_null() || util_p.is_null() {
                return None;
            }
            let init: NvmlInit = std::mem::transmute(init_p);
            if init() != 0 {
                return None;
            }
            let get_count: NvmlDeviceGetCount = std::mem::transmute(count_p);
            let get_handle: NvmlDeviceGetHandle = std::mem::transmute(handle_p);
            let name_p = sym(c"nvmlDeviceGetName");
            let get_name: Option<NvmlDeviceGetName> =
                if name_p.is_null() { None } else { Some(std::mem::transmute(name_p)) };
            let power_p = sym(c"nvmlDeviceGetPowerUsage");
            let get_power: Option<NvmlDeviceGetPower> =
                if power_p.is_null() { None } else { Some(std::mem::transmute(power_p)) };
            let temp_p = sym(c"nvmlDeviceGetTemperature");
            let get_temp: Option<NvmlDeviceGetTemp> =
                if temp_p.is_null() { None } else { Some(std::mem::transmute(temp_p)) };
            let shut_p = sym(c"nvmlShutdown");
            let shutdown: Option<NvmlShutdown> =
                if shut_p.is_null() { None } else { Some(std::mem::transmute(shut_p)) };

            let mut count: u32 = 0;
            if get_count(&mut count) != 0 || count == 0 {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                return None;
            }
            let mut devices = Vec::new();
            for i in 0..count {
                let mut dev: *mut c_void = std::ptr::null_mut();
                if get_handle(i, &mut dev) == 0 && !dev.is_null() {
                    let label = if let Some(gn) = get_name {
                        let mut buf = [0i8; 96];
                        if gn(dev, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                            let bytes: Vec<u8> = buf
                                .iter()
                                .take_while(|&&c| c != 0)
                                .map(|&c| c as u8)
                                .collect();
                            let n = String::from_utf8_lossy(&bytes).trim().to_string();
                            if n.is_empty() { format!("GPU {i}") } else { n }
                        } else {
                            format!("GPU {i}")
                        }
                    } else {
                        format!("GPU {i}")
                    };
                    devices.push((label, dev));
                }
            }
            if devices.is_empty() {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                return None;
            }
            Some(Nvml {
                shutdown,
                get_util: std::mem::transmute(util_p),
                get_power,
                get_temp,
                devices,
            })
        }
    }

    fn read(&self) -> (Option<f64>, Option<f64>, Vec<(String, f64)>) {
        let mut max_util: Option<f64> = None;
        let mut total_w: f64 = 0.0;
        let mut any_w = false;
        let mut temps: Vec<(String, f64)> = Vec::new();

        for (idx, (label, dev)) in self.devices.iter().enumerate() {
            let mut util = NvmlUtilization::default();
            if unsafe { (self.get_util)(*dev, &mut util) } == 0 {
                let u = (util.gpu as f64).clamp(0.0, 100.0);
                max_util = Some(max_util.map_or(u, |m| m.max(u)));
            }
            if let Some(gp) = self.get_power {
                let mut mw: u32 = 0;
                if unsafe { gp(*dev, &mut mw) } == 0 {
                    total_w += mw as f64 / 1000.0;
                    any_w = true;
                }
            }
            if let Some(gt) = self.get_temp {
                let mut c: u32 = 0;
                if unsafe { gt(*dev, 0 /* NVML_TEMPERATURE_GPU */, &mut c) } == 0 && c < 150 {
                    let key = if self.devices.len() > 1 {
                        format!("GPU{idx} ({label})")
                    } else {
                        format!("GPU Die ({label})")
                    };
                    temps.push((key, c as f64));
                }
            }
        }
        (max_util, if any_w { Some(total_w) } else { None }, temps)
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        if let Some(s) = self.shutdown {
            unsafe {
                let _ = s();
            }
        }
    }
}

pub struct Sampler {
    prev_ticks: Option<(u64, u64, u64, u64)>,
    prev_t: Instant,
    nvml: Option<Nvml>,
}

impl Sampler {
    pub fn new(_power_map: PowerMap) -> Sampler {
        Sampler {
            prev_ticks: cpu_ticks(),
            prev_t: Instant::now(),
            nvml: Nvml::load(),
        }
    }

    pub fn sample(&mut self) -> Sample {
        let dt = self.prev_t.elapsed().as_secs_f64();
        self.prev_t = Instant::now();

        let cur_ticks = cpu_ticks();
        let cpu_util = match (self.prev_ticks, cur_ticks) {
            (Some((pu, ps, pi, pn)), Some((cu, cs, ci, cn))) => {
                let du = cu.saturating_sub(pu);
                let ds = cs.saturating_sub(ps);
                let di = ci.saturating_sub(pi);
                let dn = cn.saturating_sub(pn);
                let total = du + ds + di + dn;
                if total > 0 {
                    Some((du + ds + dn) as f64 / total as f64 * 100.0)
                } else {
                    Some(0.0)
                }
            }
            _ => None,
        };
        self.prev_ticks = cur_ticks;

        let (mem_used, mem_total) = mem_info().unwrap_or((0, 0));
        let (gpu_util, gpu_w, temps) = match &self.nvml {
            Some(n) => n.read(),
            None => (None, None, Vec::new()),
        };

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        Sample {
            timestamp,
            dt_s: dt,
            cpu_util,
            gpu_util,
            gpu_w,
            cpu_w: None,
            dram_w: None,
            ane_w: None,
            mem_used,
            mem_total,
            temps,
        }
    }
}
