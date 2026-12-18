//! pulse-processes — process snapshot, per-process CPU with the correct
//! Apple Silicon Mach timebase, genealogy, and code-signing identity
//! (Phase 2). A Rust port of the Swift build's ProcessCollector.swift +
//! SigningService.swift.
//!
//! Timebase: proc_taskinfo / rusage report CPU time in Mach absolute
//! time units. On Apple Silicon mach_timebase_info is 125/3 — one tick
//! ≈ 41.67 ns, NOT 1 ns. The pre-fix Swift code divided by 1e9 and
//! understated every per-process CPU figure by 41.67x; this crate reads
//! the live timebase from mach_timebase_info (verified 125/3 on the
//! Studio, M1 Max) and converts with it.
//!
//! Struct layouts were verified against the SDK headers on the Studio:
//! proc_taskinfo = 96 bytes (resident @8, total_user @16,
//! total_system @24, threadnum @84); proc_bsdinfo = 136 bytes
//! (ppid @16, uid @20, start_tvsec @120, start_tvusec @128);
//! rusage_info_v4 = 296 bytes (ri_user_time @16, ri_system_time @24).

use crate::ProcInfo;
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::time::{Duration, Instant};

const PROC_PIDTASKINFO: i32 = 4;
const PROC_PIDTBSDINFO: i32 = 3;
const RUSAGE_INFO_V4: i32 = 4;
const MAXPATHLEN: usize = 1024;

#[repr(C)]
struct TimebaseInfo {
    numer: u32,
    denom: u32,
}

#[repr(C)]
struct PasswdHead {
    pw_name: *const c_char,
}

extern "C" {
    fn proc_listallpids(buffer: *mut i32, buffersize: i32) -> i32;
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, buffersize: i32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut c_char, buffersize: u32) -> i32;
    fn proc_name(pid: i32, buffer: *mut c_char, buffersize: u32) -> i32;
    // rusage_info_t is a raw pointer to the caller's buffer (the Swift
    // build passes its rusage_info_v4 buffer the same way).
    fn proc_pid_rusage(pid: i32, flavor: i32, rusage: *mut c_void) -> i32;
    fn getpwuid(uid: u32) -> *mut PasswdHead;
    fn mach_timebase_info(info: *mut TimebaseInfo) -> i32;
    fn sysctl(
        mib: *mut i32,
        nmib: u32,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *mut c_void,
        newlen: usize,
    ) -> i32;
}

/// (ppid, uid, start_epoch) from sysctl KERN_PROC_PID (kinfo_proc).
/// proc_pidinfo(PROC_PIDTBSDINFO) is DENIED for other users'
/// processes on current macOS (it returns 0 for root-owned pids from
/// an unprivileged caller), while kinfo_proc stays world-readable —
/// which is why the Swift collector's ppid/uid/start are right for
/// system processes and a bsdinfo-only read is not. Field offsets
/// were verified byte-for-byte against ps ground truth on macOS
/// 27.2.1 (arm64): start tv_sec @0, p_pid @40, e_ucred.cr_uid @392,
/// e_ppid @560, struct size 648.
pub fn pid_kinfo(pid: i32) -> Option<(i32, u32, u64)> {
    let mut mib: [i32; 4] = [1, 14, 1, pid]; // CTL_KERN, KERN_PROC, KERN_PROC_PID, pid
    let mut size: usize = 0;
    let rc = unsafe {
        sysctl(mib.as_mut_ptr(), 4, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0)
    };
    if rc != 0 || size < 568 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let mut size2 = size;
    let rc = unsafe {
        sysctl(
            mib.as_mut_ptr(),
            4,
            buf.as_mut_ptr() as *mut c_void,
            &mut size2,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size2 < 568 {
        return None;
    }
    if read_i32(&buf, 40) != pid {
        return None;
    }
    Some((read_i32(&buf, 560), read_u32(&buf, 392), read_u64(&buf, 0)))
}

/// Mach ticks -> seconds using the live timebase (125/3 on Apple
/// Silicon, 1/1 on Intel where this reduces to the naive behaviour).
pub fn ticks_to_seconds() -> f64 {
    let mut tb = TimebaseInfo { numer: 0, denom: 0 };
    let rc = unsafe { mach_timebase_info(&mut tb) };
    if rc != 0 || tb.denom == 0 || tb.numer == 0 {
        return 1.0 / 1_000_000_000.0;
    }
    tb.numer as f64 / tb.denom as f64 / 1_000_000_000.0
}

pub fn timebase_ratio() -> (u32, u32) {
    let mut tb = TimebaseInfo { numer: 0, denom: 0 };
    unsafe { mach_timebase_info(&mut tb) };
    (tb.numer, tb.denom)
}

// (ProcInfo and json_esc live in lib.rs)

fn read_u64(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_ne_bytes(b)
}
fn read_u32(buf: &[u8], off: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&buf[off..off + 4]);
    u32::from_ne_bytes(b)
}
fn read_i32(buf: &[u8], off: usize) -> i32 {
    read_u32(buf, off) as i32
}

pub fn all_pids() -> Vec<i32> {
    unsafe {
        let estimated = proc_listallpids(std::ptr::null_mut(), 0);
        if estimated <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; estimated as usize + 64];
        let filled = proc_listallpids(pids.as_mut_ptr(), (pids.len() * 4) as i32);
        if filled <= 0 {
            return Vec::new();
        }
        pids.truncate(filled as usize);
        pids.retain(|&p| p > 0);
        pids
    }
}

/// Public wrapper used by the signing module's static-path fallback.
pub fn pid_path_pub(pid: i32) -> Option<String> {
    pid_path(pid)
}

fn pid_path(pid: i32) -> Option<String> {
    let mut buf = vec![0i8; MAXPATHLEN * 4];
    let rc = unsafe { proc_pidpath(pid, buf.as_mut_ptr(), buf.len() as u32) };
    if rc <= 0 {
        return None;
    }
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn pid_name(pid: i32, path: &Option<String>) -> String {
    let mut buf = vec![0i8; MAXPATHLEN];
    let rc = unsafe { proc_name(pid, buf.as_mut_ptr(), buf.len() as u32) };
    if rc > 0 {
        let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        let n = String::from_utf8_lossy(&bytes).into_owned();
        if !n.is_empty() {
            return n;
        }
    }
    match path {
        Some(p) => p.rsplit('/').next().unwrap_or(p).to_string(),
        None => format!("pid {pid}"),
    }
}

fn user_name(uid: u32, cache: &mut HashMap<u32, String>) -> String {
    if let Some(n) = cache.get(&uid) {
        return n.clone();
    }
    let name = unsafe {
        let pw = getpwuid(uid);
        if pw.is_null() || (*pw).pw_name.is_null() {
            uid.to_string()
        } else {
            let mut bytes = Vec::new();
            let mut p = (*pw).pw_name;
            while *p != 0 {
                bytes.push(*p as u8);
                p = p.add(1);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };
    cache.insert(uid, name.clone());
    name
}

/// One cached kinfo_proc result (see Collector::kinfo_cache).
#[derive(Clone, Copy)]
struct KinfoEntry {
    ppid: i32,
    uid: u32,
    start_epoch: u64,
    fetched_at: Instant,
}

/// How long a cached kinfo entry is trusted before the table is
/// re-read. Root-owned daemons — the population this cache serves —
/// keep the same (ppid, uid, start) for their whole life; 30 s
/// bounds the staleness for the rare reparenting while keeping the
/// steady-state collect free of kinfo sysctls entirely.
const KINFO_TTL: Duration = Duration::from_secs(30);
/// sizeof(kinfo_proc) on this platform (arm64 macOS 27.x), the same
/// layout pid_kinfo's field offsets were verified against.
const KINFO_STRUCT: usize = 648;

/// Stateful collector: per-process CPU% needs the previous sample's
/// totals, exactly as in the Swift collector.
pub struct Collector {
    prev_cpu: HashMap<i32, f64>,
    prev_at: HashMap<i32, Instant>,
    user_cache: HashMap<u32, String>,
    /// (pid, start_epoch) -> (path, name): path and name cannot
    /// change over a process instance's life (Swift's identityCache
    /// makes the same observation), so they are read once per
    /// instance instead of once per collect.
    identity_cache: HashMap<(i32, u64), (Option<String>, String)>,
    /// Cross-tick cache of sysctl kinfo results for the pids whose
    /// proc_pidinfo(PROC_PIDTBSDINFO) is denied — from this
    /// unprivileged collector that is every root-owned process.
    /// The uncached read costs two sysctls plus a 648-byte alloc
    /// per pid per collect (the expensive part of the ~25 ms
    /// collect the trim ablation measured); with the cache, a
    /// steady-state collect issues no kinfo sysctls at all, and a
    /// refresh issues two in total (one KERN_PROC_ALL fetch)
    /// instead of two per root-owned pid.
    kinfo_cache: HashMap<i32, KinfoEntry>,
    /// Scratch buffer for the KERN_PROC_ALL table, reused across
    /// refreshes so the refresh path does not allocate per tick.
    kinfo_buf: Vec<u8>,
    tick_seconds: f64,
}

impl Collector {
    pub fn new() -> Self {
        Collector {
            prev_cpu: HashMap::new(),
            prev_at: HashMap::new(),
            user_cache: HashMap::new(),
            identity_cache: HashMap::new(),
            kinfo_cache: HashMap::new(),
            kinfo_buf: Vec::new(),
            tick_seconds: ticks_to_seconds(),
        }
    }

    /// Fetch the whole kinfo_proc table in one sysctl pair
    /// (KERN_PROC_ALL) into the reusable scratch buffer and return
    /// pid -> (ppid, uid, start_epoch). This collapses the bsdinfo
    /// fallback from two sysctls per root-owned pid to two sysctls
    /// per refresh.
    fn fetch_kinfo_table(&mut self) -> HashMap<i32, (i32, u32, u64)> {
        let mut out = HashMap::new();
        let mut mib: [i32; 3] = [1, 14, 0]; // CTL_KERN, KERN_PROC, KERN_PROC_ALL
        let mut size: usize = 0;
        let rc = unsafe {
            sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0)
        };
        if rc != 0 || size < KINFO_STRUCT {
            return out;
        }
        if self.kinfo_buf.len() < size {
            self.kinfo_buf.resize(size, 0);
        }
        let mut size2 = self.kinfo_buf.len();
        let rc = unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                self.kinfo_buf.as_mut_ptr() as *mut c_void,
                &mut size2,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return out;
        }
        for i in 0..(size2 / KINFO_STRUCT) {
            let off = i * KINFO_STRUCT;
            let pid = read_i32(&self.kinfo_buf, off + 40);
            if pid <= 0 {
                continue;
            }
            out.insert(
                pid,
                (
                    read_i32(&self.kinfo_buf, off + 560),
                    read_u32(&self.kinfo_buf, off + 392),
                    read_u64(&self.kinfo_buf, off),
                ),
            );
        }
        out
    }

    /// Make sure every pid in `pids` has a fresh-enough kinfo_cache
    /// entry. A no-op when all entries are within KINFO_TTL (the
    /// steady state); otherwise one table fetch refreshes the whole
    /// cache, with the per-pid read kept as the fallback for any pid
    /// the table did not cover. A refresh that shows a different
    /// start_epoch for a pid drops the stale identity-cache entry,
    /// so a recycled pid can never inherit the previous process
    /// instance's cached path/name.
    fn resolve_kinfo(&mut self, pids: &[i32], now: Instant) {
        let any_stale = pids.iter().any(|pid| match self.kinfo_cache.get(pid) {
            Some(e) => now.duration_since(e.fetched_at) >= KINFO_TTL,
            None => true,
        });
        if !any_stale {
            return;
        }
        let table = self.fetch_kinfo_table();
        for (pid, (ppid, uid, start_epoch)) in &table {
            if let Some(old) = self.kinfo_cache.get(pid) {
                if old.start_epoch != *start_epoch {
                    self.identity_cache.remove(&(*pid, old.start_epoch));
                }
            }
            self.kinfo_cache.insert(
                *pid,
                KinfoEntry { ppid: *ppid, uid: *uid, start_epoch: *start_epoch, fetched_at: now },
            );
        }
        // Fallback for any pid the table fetch missed (or a failed
        // fetch): the original per-pid read.
        for pid in pids {
            let fresh = self
                .kinfo_cache
                .get(pid)
                .map_or(false, |e| now.duration_since(e.fetched_at) < KINFO_TTL);
            if !fresh {
                if let Some((ppid, uid, start_epoch)) = pid_kinfo(*pid) {
                    if let Some(old) = self.kinfo_cache.get(pid) {
                        if old.start_epoch != start_epoch {
                            self.identity_cache.remove(&(*pid, old.start_epoch));
                        }
                    }
                    self.kinfo_cache.insert(
                        *pid,
                        KinfoEntry { ppid, uid, start_epoch, fetched_at: now },
                    );
                }
            }
        }
    }

    fn collect_inner(&mut self) -> Vec<ProcInfo> {
        let now = Instant::now();
        let k = self.tick_seconds;
        // Pass A: the per-pid kernel reads. Pids whose bsdinfo is
        // denied (other users' processes) are deferred — their
        // (ppid, uid, start) comes from the kinfo cache, resolved
        // once per collect below instead of once per pid.
        struct Row {
            pid: i32,
            resident: u64,
            total_cpu: f64,
            cpu_percent: f64,
            user_secs: f64,
            sys_secs: f64,
            thread_count: i32,
            ppid: i32,
            uid: u32,
            start_epoch: u64,
            needs_kinfo: bool,
        }
        let mut rows: Vec<Row> = Vec::new();
        let mut pending: Vec<i32> = Vec::new();
        for pid in all_pids() {
            // proc_taskinfo (96 bytes)
            let mut task = [0u8; 96];
            let rc = unsafe {
                proc_pidinfo(pid, PROC_PIDTASKINFO, 0, task.as_mut_ptr() as *mut c_void, 96)
            };
            if rc != 96 {
                continue;
            }
            let resident = read_u64(&task, 8);
            let total_user_ticks = read_u64(&task, 16);
            let total_sys_ticks = read_u64(&task, 24);
            let thread_count = read_i32(&task, 84);
            let total_cpu = (total_user_ticks + total_sys_ticks) as f64 * k;
            let mut cpu_percent = 0.0;
            if let (Some(&prev), Some(&prev_t)) = (self.prev_cpu.get(&pid), self.prev_at.get(&pid)) {
                let wall = now.duration_since(prev_t).as_secs_f64();
                if wall > 0.0 {
                    cpu_percent = ((total_cpu - prev) / wall * 100.0).max(0.0);
                }
            }
            self.prev_cpu.insert(pid, total_cpu);
            self.prev_at.insert(pid, now);

            // user/system split via rusage v4 where it answers
            let mut user_secs = total_user_ticks as f64 * k;
            let mut sys_secs = total_sys_ticks as f64 * k;
            let mut rusage = [0u8; 296];
            let rusage_rc = unsafe {
                proc_pid_rusage(pid, RUSAGE_INFO_V4, rusage.as_mut_ptr() as *mut c_void)
            };
            if rusage_rc == 0 {
                user_secs = read_u64(&rusage, 16) as f64 * k;
                sys_secs = read_u64(&rusage, 24) as f64 * k;
            }

            // proc_bsdinfo (136 bytes)
            let mut bsd = [0u8; 136];
            let brc = unsafe {
                proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, bsd.as_mut_ptr() as *mut c_void, 136)
            };
            let (mut ppid, mut uid, mut start_epoch) = (0i32, 0u32, 0u64);
            let mut needs_kinfo = false;
            if brc == 136 {
                ppid = read_i32(&bsd, 16);
                uid = read_u32(&bsd, 20);
                start_epoch = read_u64(&bsd, 120);
            } else {
                // bsdinfo is denied for other users' processes;
                // kinfo_proc still answers (see pid_kinfo) — via
                // the cross-tick cache, resolved after the loop.
                needs_kinfo = true;
                pending.push(pid);
            }
            rows.push(Row {
                pid,
                resident,
                total_cpu,
                cpu_percent,
                user_secs,
                sys_secs,
                thread_count,
                ppid,
                uid,
                start_epoch,
                needs_kinfo,
            });
        }
        if !pending.is_empty() {
            self.resolve_kinfo(&pending, now);
            for row in rows.iter_mut().filter(|r| r.needs_kinfo) {
                if let Some(e) = self.kinfo_cache.get(&row.pid) {
                    row.ppid = e.ppid;
                    row.uid = e.uid;
                    row.start_epoch = e.start_epoch;
                }
            }
        }
        // Pass B: identity (cached per process instance) + output.
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let (path, name) = if row.start_epoch > 0 {
                match self.identity_cache.get(&(row.pid, row.start_epoch)) {
                    Some((p, n)) => (p.clone(), n.clone()),
                    None => {
                        let path = pid_path(row.pid);
                        let name = pid_name(row.pid, &path);
                        self.identity_cache
                            .insert((row.pid, row.start_epoch), (path.clone(), name.clone()));
                        (path, name)
                    }
                }
            } else {
                let path = pid_path(row.pid);
                (path.clone(), pid_name(row.pid, &path))
            };
            let user = user_name(row.uid, &mut self.user_cache);
            out.push(ProcInfo {
                pid: row.pid,
                ppid: row.ppid,
                name,
                path,
                cpu_percent: row.cpu_percent,
                resident_bytes: row.resident,
                lifetime_cpu_seconds: row.total_cpu,
                user_cpu_seconds: row.user_secs,
                system_cpu_seconds: row.sys_secs,
                thread_count: row.thread_count,
                uid: row.uid,
                user,
                start_epoch: row.start_epoch,
            });
        }
        // prune bookkeeping to live pids
        let live: std::collections::HashSet<i32> = out.iter().map(|p| p.pid).collect();
        self.prev_cpu.retain(|pid, _| live.contains(pid));
        self.prev_at.retain(|pid, _| live.contains(pid));
        self.identity_cache.retain(|(pid, _), _| live.contains(pid));
        self.kinfo_cache.retain(|pid, _| live.contains(pid));
        out
    }

    /// Full snapshot, sorted by cpu_percent descending (the
    /// Processes section's input).
    pub fn collect(&mut self) -> Vec<ProcInfo> {
        let mut out = self.collect_inner();
        out.sort_by(|a, b| b.cpu_percent.partial_cmp(&a.cpu_percent).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// Top `n` by cpu_percent plus the total process count, for
    /// callers that only ever read the head of the list (the app
    /// watchdog's tray/palette/alert cache). The measurement pass
    /// is collect()'s — identical per-pid reads; only the final
    /// ordering differs: a partial selection (select_nth) instead
    /// of a full sort of ~500 rows.
    pub fn collect_top(&mut self, n: usize) -> (Vec<ProcInfo>, usize) {
        let mut out = self.collect_inner();
        let total = out.len();
        if n == 0 {
            return (Vec::new(), total);
        }
        if out.len() > n {
            let cmp = |a: &ProcInfo, b: &ProcInfo| {
                b.cpu_percent.partial_cmp(&a.cpu_percent).unwrap_or(std::cmp::Ordering::Equal)
            };
            out.select_nth_unstable_by(n - 1, cmp);
            out.truncate(n);
            out.sort_by(cmp);
        } else {
            out.sort_by(|a, b| b.cpu_percent.partial_cmp(&a.cpu_percent).unwrap_or(std::cmp::Ordering::Equal));
        }
        (out, total)
    }
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

// (ancestry_from lives in lib.rs)

/// Parent chain for a process, up to launchd (pid 1) — each entry is
/// (pid, ppid, name). Stops on a missing process or a cycle.
pub fn genealogy(pid: i32) -> Vec<(i32, i32, String)> {
    let mut chain = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = pid;
    loop {
        if current <= 0 || !seen.insert(current) {
            break;
        }
        // kinfo first: it answers for every pid, including the
        // root-owned ancestors bsdinfo refuses to describe.
        let ppid = match pid_kinfo(current) {
            Some((pp, _, _)) => pp,
            None => {
                let mut bsd = [0u8; 136];
                let brc = unsafe {
                    proc_pidinfo(current, PROC_PIDTBSDINFO, 0, bsd.as_mut_ptr() as *mut c_void, 136)
                };
                if brc != 136 {
                    break;
                }
                read_i32(&bsd, 16)
            }
        };
        let path = pid_path(current);
        let name = pid_name(current, &path);
        chain.push((current, ppid, name));
        if current == 1 || ppid <= 0 || ppid == current {
            break;
        }
        current = ppid;
    }
    chain
}


/// (uid, start_epoch) for one pid from proc_bsdinfo — the kernel
/// re-read the termination path validates against (ProcessEngine
/// .terminate re-reads the same struct at signal time).
pub fn pid_uid_start(pid: i32) -> Option<(u32, u64)> {
    let mut bsd = [0u8; 136];
    let brc = unsafe {
        proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, bsd.as_mut_ptr() as *mut c_void, 136)
    };
    if brc != 136 {
        return None;
    }
    Some((read_u32(&bsd, 20), read_u64(&bsd, 120)))
}
