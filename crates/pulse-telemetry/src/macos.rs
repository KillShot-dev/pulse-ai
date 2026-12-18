//! pulse-telemetry — Apple Silicon telemetry core for Pulse AI (Phase 1).
//!
//! Productionized from the Dec 5, 2026 spike (~/pulse-rust-spike/). Zero
//! external crates: CoreFoundation / IOReport / IOHID / mach FFI declared by
//! hand. Key measured facts carried over from the spike:
//!  - IOReport ships as /usr/lib/libIOReport.dylib (no framework) -> dlopen.
//!  - Value getter is IOReportSimpleGetIntegerValue, and it intermittently
//!    segfaults inside libIOReport unless a stdio write intervenes between
//!    CreateSamples and the reads. KEEP the eprint!(".") mitigation before
//!    every value read in this file.
//!  - Energy counters: manual deltas of raw cumulative counters only.
//!    IOReportCreateSamplesDelta under-reports energy ~40x (it IS valid for
//!    state channels — the GPUPH duty cycle path uses it).
//!  - GPU utilization: "GPU Stats" GPUPH state channel, util = (1 - OFF duty).
use crate::{energy_scale_j, MemBreakdown, PowerMap, Sample};
use std::ffi::{c_char, c_void, CString};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// ---------- generic CF plumbing ----------
pub type CfType = *const c_void;
pub type CfStr = *const c_void;
pub type CfDict = *const c_void;
pub type CfArr = *const c_void;

const CF_UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(obj: CfType);
    fn CFDictionaryGetValue(dict: CfDict, key: CfType) -> CfType;
    fn CFArrayGetCount(arr: CfArr) -> isize;
    fn CFArrayGetValueAtIndex(arr: CfArr, idx: isize) -> CfType;
    fn CFStringCreateWithCString(alloc: CfType, s: *const c_char, enc: u32) -> CfStr;
    fn CFStringGetLength(s: CfStr) -> isize;
    fn CFStringGetCString(s: CfStr, buf: *mut c_char, size: isize, enc: u32) -> u8;
    fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
    fn CFNumberCreate(alloc: CfType, ty: isize, value: *const c_void) -> CfType;
    fn CFArrayCreate(alloc: CfType, values: *const CfType, n: isize, cb: *const c_void) -> CfArr;
    static kCFTypeArrayCallBacks: c_void;
    fn CFDictionaryCreate(
        alloc: CfType,
        keys: *const CfType,
        values: *const CfType,
        n: isize,
        key_cb: *const c_void,
        value_cb: *const c_void,
    ) -> CfDict;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

extern "C" {
    fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
}

pub fn cfstr(s: &str) -> CfStr {
    let c = CString::new(s).unwrap();
    unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), CF_UTF8) }
}

pub fn cf_to_string(s: CfStr) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe {
        let len = CFStringGetLength(s);
        let cap = CFStringGetMaximumSizeForEncoding(len, CF_UTF8) + 1;
        let mut buf = vec![0u8; cap.max(1) as usize];
        let ok = CFStringGetCString(s, buf.as_mut_ptr() as *mut c_char, cap, CF_UTF8);
        if ok == 0 {
            return String::new();
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..nul]).into_owned()
    }
}

pub fn cf_release(obj: CfType) {
    if !obj.is_null() {
        unsafe { CFRelease(obj) };
    }
}

/// Read a string property straight out of a channel dictionary (e.g.
/// "DriverName", "DriverID" is numeric so only string keys work here).
fn dict_string(dict: CfDict, key: &str) -> String {
    let k = cfstr(key);
    let v = unsafe { CFDictionaryGetValue(dict, k) };
    cf_release(k);
    if v.is_null() {
        return String::new();
    }
    cf_to_string(v)
}

// ---------- IOReport via dlopen ----------
type CopyChannels = unsafe extern "C" fn(CfStr, CfStr, u64, u64, u64) -> CfDict;
type CreateSamples = unsafe extern "C" fn(*mut c_void, CfDict, *mut c_void) -> CfDict;
type CreateSub = unsafe extern "C" fn(*mut c_void, CfDict, *mut CfArr, u64, CfType) -> *mut c_void;
type CreateDelta = unsafe extern "C" fn(CfDict, CfDict, CfDict) -> CfDict;
type ChanStr = unsafe extern "C" fn(CfDict) -> CfStr;
type ChanInt = unsafe extern "C" fn(CfDict) -> i64;
type ChanFormat = unsafe extern "C" fn(CfDict) -> i32;
type StateCount = unsafe extern "C" fn(CfDict) -> i32;
type StateName = unsafe extern "C" fn(CfDict, i32) -> CfStr;
type StateDuty = unsafe extern "C" fn(CfDict, i32) -> f64;

pub struct IoReport {
    copy_channels: CopyChannels,
    create_samples: CreateSamples,
    create_subscription: CreateSub,
    create_delta: CreateDelta,
    get_group: ChanStr,
    get_subgroup: ChanStr,
    get_name: ChanStr,
    get_unit: ChanStr,
    get_int: ChanInt,
    get_format: ChanFormat,
    state_count: StateCount,
    state_name: StateName,
    state_duty: StateDuty,
}

pub fn load_ioreport() -> IoReport {
    let path = CString::new("/usr/lib/libIOReport.dylib").unwrap();
    let handle = unsafe { dlopen(path.as_ptr(), 2 /* RTLD_NOW */) };
    assert!(!handle.is_null(), "dlopen IOReport failed");
    let sym = |name: &str| -> *mut c_void {
        let c = CString::new(name).unwrap();
        let p = unsafe { dlsym(handle, c.as_ptr()) };
        assert!(!p.is_null(), "dlsym {} failed", name);
        p
    };
    unsafe {
        IoReport {
            copy_channels: std::mem::transmute(sym("IOReportCopyChannelsInGroup")),
            create_samples: std::mem::transmute(sym("IOReportCreateSamples")),
            create_subscription: std::mem::transmute(sym("IOReportCreateSubscription")),
            create_delta: std::mem::transmute(sym("IOReportCreateSamplesDelta")),
            get_group: std::mem::transmute(sym("IOReportChannelGetGroup")),
            get_subgroup: std::mem::transmute(sym("IOReportChannelGetSubGroup")),
            get_name: std::mem::transmute(sym("IOReportChannelGetChannelName")),
            get_unit: std::mem::transmute(sym("IOReportChannelGetUnitLabel")),
            get_int: std::mem::transmute(sym("IOReportSimpleGetIntegerValue")),
            get_format: std::mem::transmute(sym("IOReportChannelGetFormat")),
            state_count: std::mem::transmute(sym("IOReportStateGetCount")),
            state_name: std::mem::transmute(sym("IOReportStateGetNameForIndex")),
            state_duty: std::mem::transmute(sym("IOReportStateGetDutyCycle")),
        }
    }
}

/// Extract the channel dicts from a channels/samples dictionary.
pub fn channels_of(dict: CfDict) -> Vec<CfDict> {
    let mut out = Vec::new();
    if dict.is_null() {
        return out;
    }
    let key = cfstr("IOReportChannels");
    let arr = unsafe { CFDictionaryGetValue(dict, key) } as CfArr;
    cf_release(key);
    if arr.is_null() {
        return out;
    }
    let n = unsafe { CFArrayGetCount(arr) };
    for i in 0..n {
        out.push(unsafe { CFArrayGetValueAtIndex(arr, i) } as CfDict);
    }
    out
}

pub fn copy_group(io: &IoReport, group: &str) -> CfDict {
    let g = cfstr(group);
    let d = unsafe { (io.copy_channels)(g, std::ptr::null(), 0, 0, 0) };
    cf_release(g);
    d
}

/// A live IOReport subscription for one group.
pub struct Sub {
    pub channels: CfDict,
    sub: *mut c_void,
    /// Dicts that must outlive the subscription (the unfiltered group dict
    /// a filtered channels dict borrows its channel dicts from).
    #[allow(dead_code)]
    keepalive: Vec<CfDict>,
}

impl Sub {
    pub fn sample(&self, io: &IoReport) -> CfDict {
        unsafe { (io.create_samples)(self.sub, self.channels, std::ptr::null_mut()) }
    }
}

pub fn make_sub(io: &IoReport, group: &str) -> Sub {
    let channels = copy_group(io, group);
    assert!(!channels.is_null(), "channels null for {}", group);
    let mut arr: CfArr = std::ptr::null();
    let sub = unsafe {
        (io.create_subscription)(std::ptr::null_mut(), channels, &mut arr, 0, std::ptr::null())
    };
    cf_release(arr);
    assert!(!sub.is_null(), "subscription null for {}", group);
    Sub { channels, sub, keepalive: Vec::new() }
}

/// Build a channels dict holding only the named channels of a group, so a
/// subscription (and every sample taken from it) materializes just those
/// channels instead of the whole group (Energy Model: 4 of 165; GPU Stats:
/// 1 of 160). Returns (filtered_dict, original_dict); the original must
/// stay alive because the filtered array's channel dicts are borrowed
/// from it.
fn copy_group_filtered(io: &IoReport, group: &str, names: &[&str]) -> (CfDict, CfDict) {
    let full = copy_group(io, group);
    assert!(!full.is_null(), "channels null for {}", group);
    let mut picked: Vec<CfType> = Vec::new();
    for ch in channels_of(full) {
        let name = cf_to_string(unsafe { (io.get_name)(ch) });
        if names.contains(&name.as_str()) {
            picked.push(ch);
        }
    }
    if picked.is_empty() {
        eprintln!("[telemetry] WARNING: no channels matched {:?} in group {:?}", names, group);
    }
    let arr = unsafe {
        CFArrayCreate(std::ptr::null(), picked.as_ptr(), picked.len() as isize, &kCFTypeArrayCallBacks as *const c_void)
    };
    let key = cfstr("IOReportChannels");
    let keys: [CfType; 1] = [key];
    let vals: [CfType; 1] = [arr];
    let dict = unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )
    };
    cf_release(key);
    cf_release(arr);
    (dict, full)
}

/// Subscription over name-filtered subsets of several groups combined into
/// a single channels dict, so one CreateSamples covers all of them
/// (measured cheaper than one subscription per group: libIOReport charges
/// a per-call premium at 1 Hz cadence, roughly per Energy Model channel).
pub fn make_sub_filtered_multi(io: &IoReport, parts: &[(&str, &[&str])]) -> Sub {
    let mut picked: Vec<CfType> = Vec::new();
    let mut fulls: Vec<CfDict> = Vec::new();
    for (group, names) in parts {
        let full = copy_group(io, group);
        assert!(!full.is_null(), "channels null for {}", group);
        for ch in channels_of(full) {
            let name = cf_to_string(unsafe { (io.get_name)(ch) });
            if names.contains(&name.as_str()) {
                picked.push(ch);
            }
        }
        fulls.push(full);
    }
    if picked.is_empty() {
        eprintln!("[telemetry] WARNING: combined subscription matched no channels");
    }
    let arr = unsafe {
        CFArrayCreate(std::ptr::null(), picked.as_ptr(), picked.len() as isize, &kCFTypeArrayCallBacks as *const c_void)
    };
    let key = cfstr("IOReportChannels");
    let keys: [CfType; 1] = [key];
    let vals: [CfType; 1] = [arr];
    let dict = unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )
    };
    cf_release(key);
    cf_release(arr);
    assert!(!dict.is_null(), "combined channels dict null");
    let mut arr2: CfArr = std::ptr::null();
    let sub = unsafe {
        (io.create_subscription)(std::ptr::null_mut(), dict, &mut arr2, 0, std::ptr::null())
    };
    cf_release(arr2);
    assert!(!sub.is_null(), "combined subscription null");
    Sub { channels: dict, sub, keepalive: fulls }
}

/// Subscription over a name-filtered subset of a group's channels.
pub fn make_sub_filtered(io: &IoReport, group: &str, names: &[&str]) -> Sub {
    let (channels, full) = copy_group_filtered(io, group, names);
    assert!(!channels.is_null(), "filtered channels null for {}", group);
    let mut arr: CfArr = std::ptr::null();
    let sub = unsafe {
        (io.create_subscription)(std::ptr::null_mut(), channels, &mut arr, 0, std::ptr::null())
    };
    cf_release(arr);
    assert!(!sub.is_null(), "filtered subscription null for {}", group);
    Sub { channels, sub, keepalive: vec![full] }
}

// ---------- channel values ----------
#[derive(Clone, Debug)]
pub struct ChanVal {
    pub group: String,
    pub subgroup: String,
    pub name: String,
    pub driver: String,
    pub unit: String,
    pub value: i64,
}

impl ChanVal {
    /// Stable identity of a channel across snapshots.
    pub fn key(&self) -> String {
        format!("{}|{}|{}|{}", self.group, self.subgroup, self.name, self.driver)
    }
}

/// Read one channel dict's simple integer value. Returns None for non-simple
/// formats. The eprint! is the measured anti-segfault mitigation — keep it.
fn read_simple(io: &IoReport, ch: CfDict) -> Option<ChanVal> {
    if unsafe { (io.get_format)(ch) } != 1 {
        return None;
    }
    let group = cf_to_string(unsafe { (io.get_group)(ch) });
    let subgroup = cf_to_string(unsafe { (io.get_subgroup)(ch) });
    let name = cf_to_string(unsafe { (io.get_name)(ch) });
    let unit = cf_to_string(unsafe { (io.get_unit)(ch) });
    let driver = dict_string(ch, "DriverName");
    // WORKAROUND (measured in the spike, reproduced in C): a stdio write must
    // intervene between CreateSamples and IOReportSimpleGetIntegerValue reads
    // or the getter intermittently segfaults inside libIOReport.
    eprint!(".");
    let value = unsafe { (io.get_int)(ch) };
    Some(ChanVal { group, subgroup, name, driver, unit, value })
}

/// All simple-format channel values in a sample.
pub fn read_all_simple(io: &IoReport, sample: CfDict) -> Vec<ChanVal> {
    let mut out = Vec::new();
    for ch in channels_of(sample) {
        if let Some(cv) = read_simple(io, ch) {
            out.push(cv);
        }
    }
    out
}

/// Simple-format values for the named channels only (cheap per-tick path).
pub fn read_named(io: &IoReport, sample: CfDict, names: &[&str]) -> Vec<ChanVal> {
    let mut out = Vec::new();
    for ch in channels_of(sample) {
        if unsafe { (io.get_format)(ch) } != 1 {
            continue;
        }
        let name = cf_to_string(unsafe { (io.get_name)(ch) });
        if !names.contains(&name.as_str()) {
            continue;
        }
        let unit = cf_to_string(unsafe { (io.get_unit)(ch) });
        let driver = dict_string(ch, "DriverName");
        let group = cf_to_string(unsafe { (io.get_group)(ch) });
        let subgroup = cf_to_string(unsafe { (io.get_subgroup)(ch) });
        eprint!("."); // mitigation, see read_simple
        let value = unsafe { (io.get_int)(ch) };
        out.push(ChanVal { group, subgroup, name, driver, unit, value });
    }
    out
}

/// GPU utilization from the GPUPH state channel of a *delta* sample:
/// util% = (1 - duty_cycle("OFF")) * 100. CreateSamplesDelta is valid here.
pub fn gpu_util_from_delta(io: &IoReport, delta: CfDict) -> Option<f64> {
    for ch in channels_of(delta) {
        let name = cf_to_string(unsafe { (io.get_name)(ch) });
        if name != "GPUPH" {
            continue;
        }
        let n = unsafe { (io.state_count)(ch) };
        for i in 0..n {
            let sn = cf_to_string(unsafe { (io.state_name)(ch, i) });
            if sn == "OFF" {
                let off = unsafe { (io.state_duty)(ch, i) };
                return Some((1.0 - off) * 100.0);
            }
        }
        return None;
    }
    None
}

// (energy_scale_j lives in lib.rs)

// ---------- mach CPU / memory ----------
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct VmStats64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
}

extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics64(host: u32, flavor: i32, out: *mut VmStats64, out_count: *mut u32) -> i32;
    fn host_page_size(host: u32, out: *mut usize) -> i32;
    fn sysctlbyname(name: *const c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> i32;
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CpuLoadInfo {
    user: u32,
    system: u32,
    idle: u32,
    nice: u32,
}

/// (user, system, idle, nice) tick sums across all CPUs, via
/// host_statistics(HOST_CPU_LOAD_INFO) — the aggregate counters directly,
/// instead of host_processor_info's per-CPU array allocation + summation
/// (profiled ~10x cheaper per call).
pub fn cpu_ticks() -> Option<(u64, u64, u64, u64)> {
    extern "C" {
        fn host_statistics(host: u32, flavor: i32, out: *mut CpuLoadInfo, out_count: *mut u32) -> i32;
    }
    unsafe {
        let host = mach_host_self();
        let mut info = CpuLoadInfo::default();
        let mut count = (std::mem::size_of::<CpuLoadInfo>() / 4) as u32;
        let kr = host_statistics(host, 3 /* HOST_CPU_LOAD_INFO */, &mut info, &mut count);
        if kr != 0 {
            return None;
        }
        Some((info.user as u64, info.system as u64, info.idle as u64, info.nice as u64))
    }
}

/// Read detailed memory breakdown (active, wired, compressed, inactive, free, total).
pub fn mem_breakdown() -> Option<MemBreakdown> {
    unsafe {
        let host = mach_host_self();
        let mut stats = VmStats64::default();
        let mut count = (std::mem::size_of::<VmStats64>() / 4) as u32;
        let kr = host_statistics64(host, 4 /* HOST_VM_INFO64 */, &mut stats, &mut count);
        if kr != 0 {
            return None;
        }
        static CACHED: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
        let &(ps, total) = CACHED.get_or_init(|| {
            let mut ps: usize = 0;
            host_page_size(mach_host_self(), &mut ps);
            let mut total: u64 = 0;
            let mut len = std::mem::size_of::<u64>();
            let name = CString::new("hw.memsize").unwrap();
            sysctlbyname(name.as_ptr(), &mut total as *mut u64 as *mut c_void, &mut len, std::ptr::null_mut(), 0);
            (ps as u64, total)
        });
        let active_bytes = stats.active_count as u64 * ps;
        let wired_bytes = stats.wire_count as u64 * ps;
        let compressed_bytes = stats.compressor_page_count as u64 * ps;
        let inactive_bytes = stats.inactive_count as u64 * ps;
        let free_bytes = stats.free_count as u64 * ps;
        let used_bytes = active_bytes + wired_bytes + compressed_bytes;
        Some(MemBreakdown {
            active_bytes,
            wired_bytes,
            compressed_bytes,
            inactive_bytes,
            free_bytes,
            used_bytes,
            total_bytes: total,
        })
    }
}

/// (used_bytes, total_bytes). "Used" = (active + wired) pages, the same
/// method-dependent definition the spike used.
pub fn mem_info() -> Option<(u64, u64)> {
    let b = mem_breakdown()?;
    Some((b.active_bytes + b.wired_bytes, b.total_bytes))
}

// ---------- temperatures via IOHIDEventSystem ----------
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDEventSystemClientCreate(alloc: CfType) -> *mut c_void;
    fn IOHIDEventSystemClientSetMatching(client: *mut c_void, matching: CfDict) -> i32;
    fn IOHIDEventSystemClientCopyServices(client: *mut c_void) -> CfArr;
    fn IOHIDServiceClientCopyProperty(service: CfType, key: CfStr) -> CfType;
    fn IOHIDServiceClientCopyEvent(service: CfType, ty: i32, options: i32, timeout: f64) -> CfType;
    fn IOHIDEventGetFloatValue(event: CfType, field: i32) -> f64;
}

/// Enumerates temperature services once; reads die temps on demand.
/// Service refs are borrowed from the services array, which is kept alive
/// for the life of the reader.
pub struct TempReader {
    _client: *mut c_void,
    _services: CfArr,
    die_services: Vec<(String, CfType)>,
    all_services: Vec<(String, CfType)>,
}

impl TempReader {
    pub fn new() -> Option<TempReader> {
        unsafe {
            let client = IOHIDEventSystemClientCreate(std::ptr::null());
            if client.is_null() {
                return None;
            }
            let k_page = cfstr("PrimaryUsagePage");
            let k_usage = cfstr("PrimaryUsage");
            let mut page_val: i32 = 0xff00;
            let mut usage_val: i32 = 5;
            let v_page = CFNumberCreate(std::ptr::null(), 3, &mut page_val as *mut i32 as *const c_void);
            let v_usage = CFNumberCreate(std::ptr::null(), 3, &mut usage_val as *mut i32 as *const c_void);
            let keys: [CfType; 2] = [k_page, k_usage];
            let vals: [CfType; 2] = [v_page, v_usage];
            let dict = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                2,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            );
            IOHIDEventSystemClientSetMatching(client, dict);
            cf_release(dict);
            cf_release(k_page);
            cf_release(k_usage);
            cf_release(v_page);
            cf_release(v_usage);
            let services = IOHIDEventSystemClientCopyServices(client);
            if services.is_null() {
                cf_release(client as CfType);
                return None;
            }
            let key_product = cfstr("Product");
            let n = CFArrayGetCount(services);
            let mut all = Vec::new();
            let mut die = Vec::new();
            for i in 0..n {
                let svc = CFArrayGetValueAtIndex(services, i);
                let name_ref = IOHIDServiceClientCopyProperty(svc, key_product);
                let name = if name_ref.is_null() { String::from("?") } else { cf_to_string(name_ref) };
                if !name_ref.is_null() {
                    cf_release(name_ref);
                }
                if name.to_lowercase().contains("tdie") {
                    die.push((name.clone(), svc));
                }
                all.push((name, svc));
            }
            cf_release(key_product);
            Some(TempReader { _client: client, _services: services, die_services: die, all_services: all })
        }
    }

    pub fn service_count(&self) -> usize {
        self.all_services.len()
    }

    pub fn die_sensor_names(&self) -> Vec<String> {
        self.die_services.iter().map(|(n, _)| n.clone()).collect()
    }

    fn read_one(svc: CfType) -> Option<f64> {
        unsafe {
            let ev = IOHIDServiceClientCopyEvent(svc, 15 /* kIOHIDEventTypeTemperature */, 0, 0.0);
            if ev.is_null() {
                return None;
            }
            let v = IOHIDEventGetFloatValue(ev, 15 << 16);
            cf_release(ev);
            if v.is_nan() || v <= -100.0 || v >= 300.0 {
                None
            } else {
                Some(v)
            }
        }
    }

    /// Die temperatures (services whose Product name contains "tdie").
    /// Falls back to all services if no tdie sensors were found.
    pub fn read_die_temps(&self) -> Vec<(String, f64)> {
        // Multiple IOHID services can share one Product name (26 tdie
        // services map to tdie0..tdie10 here); dedupe by name keeping the
        // max reading so the JSON object has unique keys.
        let src = if self.die_services.is_empty() { &self.all_services } else { &self.die_services };
        let mut by_name: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
        for (name, svc) in src {
            if let Some(v) = Self::read_one(*svc) {
                let e = by_name.entry(name.clone()).or_insert(v);
                if v > *e {
                    *e = v;
                }
            }
        }
        by_name.into_iter().collect()
    }
}

// ---------- sampler ----------
// (PowerMap, Sample, json_escape live in lib.rs)

/// Stateful sampler. Construction takes baseline readings (including a
/// warm-up sample — fresh subscriptions can carry unpopulated channels);
/// each `sample()` call then reports deltas over the real elapsed interval.
pub struct Sampler {
    io: IoReport,
    /// Fast path, sampled every tick: GPU energy channels (Energy Model)
    /// + the GPUPH state channel (GPU Stats) in ONE combined subscription
    /// — one CreateSamples per tick instead of two, and no per-tick cost
    /// for the slow channels below.
    fast: Sub,
    /// Slow path: CPU/DRAM/ANE energy channels, sampled on a 30 s cadence.
    /// On macOS 27.2.1 these counters are frozen at 1 Hz timescales
    /// (Phase 1 R&D), so reading them every tick bought nothing; a 30 s
    /// window still detects any revival and bounds their (substantial)
    /// per-channel CreateSamples cost to ~1/30th.
    slow: Option<Sub>,
    temps: Option<TempReader>,
    power_map: PowerMap,
    fast_names: Vec<String>,
    slow_names: Vec<String>,
    prev_fast_vals: Vec<ChanVal>,
    prev_slow_vals: Vec<ChanVal>,
    prev_fast_sample: CfDict,
    /// Latest slow-path watts (cpu, dram, ane); None until a slow window
    /// with an advancing counter produces a value.
    slow_watts: (Option<f64>, Option<f64>, Option<f64>),
    /// Whether each slow counter advanced in the previous slow window.
    /// A slow value is published only after advancement in TWO consecutive
    /// windows: these counters update in rare batches on macOS 27.2.1, and
    /// a single batch landing in one 30 s window produced implausible
    /// one-off figures (57 W idle DRAM) when published directly.
    slow_adv: (bool, bool, bool),
    prev_ticks: Option<(u64, u64, u64, u64)>,
    prev_t: Instant,
    last_slow_t: Instant,
    tick: u64,
    cached_temps: Vec<(String, f64)>,
}

/// How often the slow (CPU/DRAM/ANE) subscription is sampled.
const SLOW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

impl Sampler {
    pub fn new(power_map: PowerMap) -> Sampler {
        let io = load_ioreport();
        // Fast path = GPU energy channels + GPUPH in one subscription.
        let fast_names: Vec<String> = power_map.gpu.clone();
        let fast_refs: Vec<&str> = fast_names.iter().map(|s| s.as_str()).collect();
        let fast = make_sub_filtered_multi(&io, &[("Energy Model", &fast_refs[..]), ("GPU Stats", &["GPUPH"][..])]);
        // Slow path = CPU/DRAM/ANE channels (deduped).
        let mut slow_names: Vec<String> = Vec::new();
        for list in [&power_map.cpu, &power_map.dram, &power_map.ane] {
            for n in list {
                if !slow_names.contains(n) {
                    slow_names.push(n.clone());
                }
            }
        }
        let slow = if slow_names.is_empty() {
            None
        } else {
            let slow_refs: Vec<&str> = slow_names.iter().map(|s| s.as_str()).collect();
            Some(make_sub_filtered(&io, "Energy Model", &slow_refs))
        };
        // warm-up: discard one sample from each subscription
        let warm = fast.sample(&io);
        cf_release(warm);
        if let Some(s) = &slow {
            let warm_s = s.sample(&io);
            cf_release(warm_s);
        }
        std::thread::sleep(std::time::Duration::from_millis(300));

        // Baselines: the fast baseline sample doubles as the previous
        // sample for the first GPUPH delta.
        let prev_fast_sample = fast.sample(&io);
        let frefs: Vec<&str> = fast_names.iter().map(|s| s.as_str()).collect();
        let prev_fast_vals = read_named(&io, prev_fast_sample, &frefs);
        let prev_slow_vals = match &slow {
            Some(s) => {
                let s0 = s.sample(&io);
                let srefs: Vec<&str> = slow_names.iter().map(|s| s.as_str()).collect();
                let v = read_named(&io, s0, &srefs);
                cf_release(s0);
                v
            }
            None => Vec::new(),
        };
        let now = Instant::now();
        Sampler {
            io,
            fast,
            slow,
            temps: TempReader::new(),
            power_map,
            fast_names,
            slow_names,
            prev_fast_vals,
            prev_slow_vals,
            prev_fast_sample,
            slow_watts: (None, None, None),
            slow_adv: (false, false, false),
            prev_ticks: cpu_ticks(),
            prev_t: now,
            last_slow_t: now,
            tick: 0,
            cached_temps: Vec::new(),
        }
    }

    /// Returns (watts, advanced): `advanced` reports whether the summed raw
    /// counters moved at all over the interval (used by the slow path's
    /// two-window confirmation rule).
    fn watts(prev: &[ChanVal], cur: &[ChanVal], names: &[String], dt: f64, zero_is_none: bool) -> (Option<f64>, bool) {
        let mut total_j = 0.0f64;
        let mut raw_delta: i64 = 0;
        let mut any = false;
        for name in names {
            for c in cur.iter().filter(|c| &c.name == name) {
                let scale = match energy_scale_j(&c.unit) {
                    Some(s) => s,
                    None => return (None, false),
                };
                let prev = prev
                    .iter()
                    .filter(|p| p.name == c.name && p.driver == c.driver)
                    .map(|p| p.value)
                    .next()
                    .unwrap_or(c.value);
                let d = (c.value - prev).max(0);
                raw_delta += d;
                total_j += d as f64 * scale;
                any = true;
            }
        }
        // A counter that never advances (the frozen CPU/DRAM/ANE aggregates
        // on macOS 27.2.1) is reported as null, not a fake 0.000 W. Real
        // counters accumulate thousands of mJ/s even at idle, so an exactly
        // zero raw delta over a whole interval means "not advancing".
        let watts = if any && dt > 0.0 && !(zero_is_none && raw_delta == 0) {
            Some(total_j / dt)
        } else {
            None
        };
        (watts, any && raw_delta > 0)
    }

    pub fn sample(&mut self) -> Sample {
        // Fast path: one combined CreateSamples per tick (GPU energy +
        // GPUPH state), GPU power from manual counter deltas, GPU util
        // from the state-duty delta against the previous fast sample.
        let now_f = self.fast.sample(&self.io);
        let dt = self.prev_t.elapsed().as_secs_f64();
        self.prev_t = Instant::now();
        let frefs: Vec<&str> = self.fast_names.iter().map(|s| s.as_str()).collect();
        let cur_fast = read_named(&self.io, now_f, &frefs);
        let gpu_w = Self::watts(&self.prev_fast_vals, &cur_fast, &self.power_map.gpu, dt, false).0;
        self.prev_fast_vals = cur_fast;

        let delta = unsafe { (self.io.create_delta)(self.prev_fast_sample, now_f, std::ptr::null_mut()) };
        let gpu_util = if delta.is_null() { None } else { gpu_util_from_delta(&self.io, delta) };
        cf_release(delta);
        cf_release(self.prev_fast_sample);
        self.prev_fast_sample = now_f;

        // Slow path: CPU/DRAM/ANE on a 30 s cadence (see the field docs).
        // Watts are computed over the real slow interval; the latest
        // values are reported on every tick in between.
        if let Some(slow) = &self.slow {
            if self.last_slow_t.elapsed() >= SLOW_INTERVAL {
                let slow_dt = self.last_slow_t.elapsed().as_secs_f64();
                self.last_slow_t = Instant::now();
                let s_now = slow.sample(&self.io);
                let srefs: Vec<&str> = self.slow_names.iter().map(|s| s.as_str()).collect();
                let cur_slow = read_named(&self.io, s_now, &srefs);
                cf_release(s_now);
                let (cw, c_adv) = Self::watts(&self.prev_slow_vals, &cur_slow, &self.power_map.cpu, slow_dt, true);
                let (dw, d_adv) = Self::watts(&self.prev_slow_vals, &cur_slow, &self.power_map.dram, slow_dt, true);
                let (aw, a_adv) = Self::watts(&self.prev_slow_vals, &cur_slow, &self.power_map.ane, slow_dt, true);
                // Publish only on the second consecutive advancing window
                // (see slow_adv docs); a lone batch update stays null.
                self.slow_watts = (
                    if c_adv && self.slow_adv.0 { cw } else { None },
                    if d_adv && self.slow_adv.1 { dw } else { None },
                    if a_adv && self.slow_adv.2 { aw } else { None },
                );
                self.slow_adv = (c_adv, d_adv, a_adv);
                self.prev_slow_vals = cur_slow;
            }
        }
        let (cpu_w, dram_w, ane_w) = self.slow_watts;

        // CPU util via tick deltas
        let cur_ticks = cpu_ticks();
        let cpu_util = match (self.prev_ticks, cur_ticks) {
            (Some((pu, ps, pi, pn)), Some((cu, cs, ci, cn))) => {
                let du = cu - pu;
                let ds = cs - ps;
                let di = ci - pi;
                let dn = cn - pn;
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
        // Temperatures move slowly and the IOHID reads are the sampler's
        // most expensive per-tick phase by wall time (profiled ~27 ms
        // wall/tick for 26 service reads): refresh every 10th tick
        // (0.1 Hz at 1 Hz cadence — die temps move on 10s+ timescales)
        // and serve the cached readings in between. All sensors are still
        // read on refresh ticks; the JSON schema is unchanged.
        self.tick = self.tick.wrapping_add(1);
        if self.tick % 10 == 1 || self.cached_temps.is_empty() {
            let fresh = self.temps.as_ref().map(|t| t.read_die_temps()).unwrap_or_default();
            if !fresh.is_empty() {
                self.cached_temps = fresh;
            }
        }
        let temps = self.cached_temps.clone();
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        Sample {
            timestamp,
            dt_s: dt,
            cpu_util,
            gpu_util,
            gpu_w,
            cpu_w,
            dram_w,
            ane_w,
            mem_used,
            mem_total,
            temps,
        }
    }
}
