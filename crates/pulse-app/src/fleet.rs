//! Fleet discovery — Bonjour, mirroring the Swift build's
//! FleetDiscovery.swift wire protocol exactly:
//!   * service type `_pulseai._tcp`, domain `local.`
//!   * the advertisement is a TXT record and nothing else — no
//!     connection is ever made to a peer; the TXT record is the
//!     whole conversation (v / id / engines / models / cpu / memfree)
//!   * own service is recognised (and excluded) by the stable
//!     instance id in the TXT record
//!   * TXT refreshed every 10 s; peers pruned when their record is
//!     older than 45 s
//! Implemented over the dns_sd C API (libSystem) — the same
//! mDNSResponder the Swift build's NetService talks to.

use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_void, CString};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(target_os = "macos")]
const SERVICE_TYPE: &str = "_pulseai._tcp";
#[cfg(target_os = "macos")]
const DOMAIN: &str = "local.";

#[cfg(target_os = "macos")]
type DNSServiceRef = *mut c_void;
#[cfg(target_os = "macos")]
type DNSRecordRef = *mut c_void;

#[cfg(target_os = "macos")]
#[link(name = "System", kind = "dylib")]
extern "C" {
    fn DNSServiceRegister(
        ref_out: *mut DNSServiceRef,
        flags: u32,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port: u16,
        txt_len: u16,
        txt_record: *const u8,
        callback: Option<
            extern "C" fn(DNSServiceRef, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void),
        >,
        context: *mut c_void,
    ) -> i32;
    // DNSServiceBrowseReply: (ref, flags, interfaceIndex, errorCode,
    // name, regtype, domain, context) — the interface parameter is
    // part of the ABI; leaving it out shifts error/name/domain.
    fn DNSServiceBrowse(
        ref_out: *mut DNSServiceRef,
        flags: u32,
        interface_index: u32,
        regtype: *const c_char,
        domain: *const c_char,
        callback: Option<
            extern "C" fn(
                DNSServiceRef,
                u32,
                u32,
                i32,
                *const c_char,
                *const c_char,
                *const c_char,
                *mut c_void,
            ),
        >,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceResolve(
        ref_out: *mut DNSServiceRef,
        flags: u32,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        callback: Option<
            extern "C" fn(
                DNSServiceRef,
                u32,
                u32,
                i32,
                *const c_char,
                *const c_char,
                u16,
                u16,
                *const u8,
                *mut c_void,
            ),
        >,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceUpdateRecord(
        ref_: DNSServiceRef,
        record_ref: DNSRecordRef,
        flags: u32,
        len: u16,
        data: *const u8,
        ttl: u32,
    ) -> i32;
    fn DNSServiceRefSockFD(ref_: DNSServiceRef) -> i32;
    fn DNSServiceProcessResult(ref_: DNSServiceRef) -> i32;
    fn DNSServiceRefDeallocate(ref_: DNSServiceRef);
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[cfg(target_os = "macos")]
const POLLIN: i16 = 0x0001;

#[derive(Debug, Clone)]
pub struct FleetPeer {
    pub id: String,
    pub name: String,
    pub engines: i64,
    pub models: i64,
    pub cpu_fraction: f64,
    pub mem_free_fraction: f64,
    pub updated_at: Instant,
    pub updated_epoch: f64,
}

impl FleetPeer {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"id\":\"{}\",\"name\":\"{}\",\"engines\":{},\"models\":{},\"cpu_fraction\":{:.3},\"mem_free_fraction\":{:.3},\"updated_at\":{}}}",
            pulse_processes::json_esc(&self.id),
            pulse_processes::json_esc(&self.name),
            self.engines,
            self.models,
            self.cpu_fraction,
            self.mem_free_fraction,
            self.updated_epoch,
        )
    }
}

#[derive(Default, Clone, Copy)]
pub struct Summary {
    pub engines: i64,
    pub models: i64,
    pub cpu: f64,
    pub memfree: f64,
}

struct Inner {
    instance_id: String,
    peers: Mutex<HashMap<String, FleetPeer>>,
    /// (name) join announcements waiting for the refresh drain.
    joins: Mutex<Vec<String>>,
    summary: Mutex<(u64, Summary)>, // version, values
    /// The TXT record as last published (Neon 038 R39): set_summary
    /// compares the new record against it and skips the version
    /// bump — and with it the DNSServiceUpdateRecord write — when
    /// the quantized record is unchanged.
    last_txt: Mutex<Vec<u8>>,
}

#[derive(Clone)]
pub struct Fleet {
    inner: Arc<Inner>,
}

pub enum FleetChange {
    Joined(String), // announcement text
    Left,
}

fn txt_wire(pairs: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in pairs {
        let entry = format!("{}={}", k, v);
        let bytes = entry.as_bytes();
        if bytes.len() > 255 {
            continue;
        }
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out
}

fn summary_txt(id: &str, s: &Summary) -> Vec<u8> {
    // Neon 038 R39: quantize the advertised values to 2% steps.
    // The raw figures change on nearly every sample, and every
    // distinct TXT is a new Bonjour record version — the record
    // churned constantly for changes no peer can act on. Peers
    // consume "roughly how busy / how much memory is free", which
    // 2% steps preserve. The wire format itself is unchanged.
    let q = |v: f64| (v * 50.0).round() / 50.0;
    txt_wire(&[
        ("v", "1".to_string()),
        ("id", id.to_string()),
        ("engines", s.engines.to_string()),
        ("models", s.models.to_string()),
        ("cpu", format!("{:.3}", q(s.cpu.clamp(0.0, 1.0)))),
        ("memfree", format!("{:.3}", q(s.memfree.clamp(0.0, 1.0)))),
    ])
}

#[cfg(target_os = "macos")]
fn parse_txt(data: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i < data.len() {
        let len = data[i] as usize;
        i += 1;
        if i + len > data.len() {
            break;
        }
        let chunk = &data[i..i + len];
        i += len;
        if let Ok(s) = std::str::from_utf8(chunk) {
            if let Some(eq) = s.find('=') {
                map.insert(s[..eq].to_string(), s[eq + 1..].to_string());
            } else {
                map.insert(s.to_string(), String::new());
            }
        }
    }
    map
}

#[cfg(target_os = "macos")]
extern "C" fn register_callback(
    _ref: DNSServiceRef,
    _flags: u32,
    error: i32,
    name: *const c_char,
    _regtype: *const c_char,
    _domain: *const c_char,
    _ctx: *mut c_void,
) {
    if error != 0 {
        eprintln!("[fleet] register error {error}");
    } else {
        let n = unsafe {
            std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned()
        };
        eprintln!("[fleet] advertising as {n}");
    }
}

#[cfg(target_os = "macos")]
struct ResolveCtx {
    inner: Arc<Inner>,
    service_name: String,
}

#[cfg(target_os = "macos")]
extern "C" fn resolve_callback(
    _ref: DNSServiceRef,
    _flags: u32,
    _interface: u32,
    error: i32,
    _fullname: *const c_char,
    _host: *const c_char,
    _port: u16,
    txt_len: u16,
    txt_record: *const u8,
    ctx: *mut c_void,
) {
    if error != 0 || ctx.is_null() {
        return;
    }
    let rctx = unsafe { &*(ctx as *const ResolveCtx) };
    let data = unsafe { std::slice::from_raw_parts(txt_record, txt_len as usize) };
    let record = parse_txt(data);
    let Some(id) = record.get("id").cloned() else {
        return;
    };
    if id == rctx.inner.instance_id {
        return; // our own advertisement — Swift excludes it the same way
    }
    let peer = FleetPeer {
        id: id.clone(),
        name: rctx.service_name.clone(),
        engines: record.get("engines").and_then(|s| s.parse().ok()).unwrap_or(0),
        models: record.get("models").and_then(|s| s.parse().ok()).unwrap_or(0),
        cpu_fraction: record.get("cpu").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        mem_free_fraction: record
            .get("memfree")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0),
        updated_at: Instant::now(),
        updated_epoch: crate::now_epoch_f(),
    };
    let mut peers = rctx.inner.peers.lock().unwrap();
    // Neon 038 R58: a re-resolve whose displayed fields are
    // identical to the stored peer is a liveness signal only —
    // refresh updated_at (the staleness prune reads it) and leave
    // the serialized fields, including updated_epoch, untouched,
    // so the peer's JSON doesn't churn on every resolve cycle.
    if let Some(existing) = peers.get_mut(&id) {
        if existing.name == peer.name
            && existing.engines == peer.engines
            && existing.models == peer.models
            && existing.cpu_fraction == peer.cpu_fraction
            && existing.mem_free_fraction == peer.mem_free_fraction
        {
            existing.updated_at = Instant::now();
            return;
        }
    }
    let is_new = !peers.contains_key(&id);
    if is_new {
        rctx.inner.joins.lock().unwrap().push(format!(
            "{} joined the fleet — {} engines, {} models.",
            peer.name, peer.engines, peer.models
        ));
    }
    peers.insert(id, peer);
}

#[cfg(target_os = "macos")]
extern "C" fn browse_callback(
    _ref: DNSServiceRef,
    flags: u32,
    _interface: u32,
    error: i32,
    name: *const c_char,
    regtype: *const c_char,
    domain: *const c_char,
    ctx: *mut c_void,
) {
    // DNSServiceBrowseReply carries (flags, interfaceIndex, error):
    // omitting the interface parameter shifts every later argument,
    // and the interface index (nonzero) then reads as an error and
    // silently drops every discovery. Verified live in Phase 5.
    const K_FLAGS_ADD: u32 = 0x2;
    if error != 0 || ctx.is_null() {
        return;
    }
    if flags & K_FLAGS_ADD == 0 {
        // Removal: Swift leaves retirement to the 45 s staleness
        // prune; mirror that.
        return;
    }
    // ctx is a leaked Arc<Inner> (see Fleet::start): rebuild a
    // counted reference for the duration of this call.
    let inner: Arc<Inner> = unsafe {
        let p = ctx as *const Inner;
        Arc::increment_strong_count(p);
        Arc::from_raw(p)
    };
    let service_name = unsafe { std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned() };
    // Resolve synchronously (LAN resolves land in milliseconds; a
    // 2 s poll cap bounds the pathological case).
    let rctx = ResolveCtx {
        inner,
        service_name,
    };
    let ctx_ptr = &rctx as *const ResolveCtx as *mut c_void;
    let mut resolve_ref: DNSServiceRef = std::ptr::null_mut();
    let rc = unsafe {
        DNSServiceResolve(
            &mut resolve_ref,
            0,
            0,
            name,
            regtype,
            domain,
            Some(resolve_callback),
            ctx_ptr,
        )
    };
    if rc != 0 || resolve_ref.is_null() {
        return;
    }
    let fd = unsafe { DNSServiceRefSockFD(resolve_ref) };
    let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
    let pr = unsafe { poll(&mut pfd, 1, 2000) };
    if pr > 0 && pfd.revents & POLLIN != 0 {
        unsafe { DNSServiceProcessResult(resolve_ref) };
    }
    unsafe { DNSServiceRefDeallocate(resolve_ref) };
    // rctx (and its Arc clone) drops here, after the callback ran.
}

impl Fleet {
    #[cfg(target_os = "macos")]
    pub fn start(instance_id: String) -> Fleet {
        let inner = Arc::new(Inner {
            instance_id,
            peers: Mutex::new(HashMap::new()),
            joins: Mutex::new(Vec::new()),
            summary: Mutex::new((0, Summary::default())),
            last_txt: Mutex::new(Vec::new()),
        });
        let fleet = Fleet { inner: inner.clone() };

        // Register thread: owns the register ref; processes results
        // and applies TXT updates when the summary version moves.
        {
            let inner = inner.clone();
            std::thread::spawn(move || {
                let name = crate::shim::computer_name();
                let c_name = CString::new(name).unwrap_or_default();
                let c_type = CString::new(SERVICE_TYPE).unwrap();
                let c_domain = CString::new(DOMAIN).unwrap();
                let txt = {
                    let (v, s) = *inner.summary.lock().unwrap();
                    let _ = v;
                    summary_txt(&inner.instance_id, &s)
                };
                let mut service_ref: DNSServiceRef = std::ptr::null_mut();
                let rc = unsafe {
                    DNSServiceRegister(
                        &mut service_ref,
                        0,
                        0,
                        c_name.as_ptr(),
                        c_type.as_ptr(),
                        c_domain.as_ptr(),
                        std::ptr::null(),
                        9u16.to_be(), // port 9, as Swift's NetService
                        txt.len() as u16,
                        txt.as_ptr(),
                        Some(register_callback),
                        std::ptr::null_mut(),
                    )
                };
                if rc != 0 || service_ref.is_null() {
                    eprintln!("[fleet] DNSServiceRegister failed: {rc}");
                    return;
                }
                let fd = unsafe { DNSServiceRefSockFD(service_ref) };
                let mut applied_version = 0u64;
                loop {
                    let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
                    let pr = unsafe { poll(&mut pfd, 1, 500) };
                    if pr > 0 && pfd.revents & POLLIN != 0 {
                        if unsafe { DNSServiceProcessResult(service_ref) } != 0 {
                            break;
                        }
                    }
                    let (version, summary) = *inner.summary.lock().unwrap();
                    if version != applied_version {
                        applied_version = version;
                        let txt = summary_txt(&inner.instance_id, &summary);
                        unsafe {
                            DNSServiceUpdateRecord(
                                service_ref,
                                std::ptr::null_mut(),
                                0,
                                txt.len() as u16,
                                txt.as_ptr(),
                                0,
                            );
                        }
                    }
                }
                unsafe { DNSServiceRefDeallocate(service_ref) };
            });
        }

        // Browse thread: owns the browse ref.
        {
            // Leak one strong reference as the callback context; the
            // browse thread lives for the process lifetime, as does
            // the Swift build's NetServiceBrowser.
            struct SendPtr(*mut c_void);
            // The pointer is only ever used to rebuild an Arc<Inner>
            // inside the browse/resolve callbacks.
            unsafe impl Send for SendPtr {}
            let ctx = SendPtr(Arc::into_raw(inner.clone()) as *mut c_void);
            std::thread::spawn(move || {
                // Whole-struct capture (a field-only use would capture
                // the raw pointer disjointly and lose the Send impl).
                let ctx = ctx;
                let c_type = CString::new(SERVICE_TYPE).unwrap();
                let c_domain = CString::new(DOMAIN).unwrap();
                let mut browse_ref: DNSServiceRef = std::ptr::null_mut();
                let rc = unsafe {
                    DNSServiceBrowse(
                        &mut browse_ref,
                        0,
                        0,
                        c_type.as_ptr(),
                        c_domain.as_ptr(),
                        Some(browse_callback),
                        ctx.0,
                    )
                };
                if rc != 0 || browse_ref.is_null() {
                    eprintln!("[fleet] DNSServiceBrowse failed: {rc}");
                    return;
                }
                let fd = unsafe { DNSServiceRefSockFD(browse_ref) };
                loop {
                    let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
                    let pr = unsafe { poll(&mut pfd, 1, 1000) };
                    if pr > 0 && pfd.revents & POLLIN != 0 {
                        if unsafe { DNSServiceProcessResult(browse_ref) } != 0 {
                            break;
                        }
                    }
                }
            });
        }

        fleet
    }

    #[cfg(target_os = "windows")]
    pub fn start(instance_id: String) -> Fleet {
        use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
        use std::time::Duration;

        const MCAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 88);
        const MCAST_PORT: u16 = 53540;

        let inner = Arc::new(Inner {
            instance_id,
            peers: Mutex::new(HashMap::new()),
            joins: Mutex::new(Vec::new()),
            summary: Mutex::new((0, Summary::default())),
            last_txt: Mutex::new(Vec::new()),
        });
        let fleet = Fleet { inner: inner.clone() };

        // Multicast beacon broadcaster (10s cadence, read-only LAN summary).
        {
            let inner = inner.clone();
            std::thread::spawn(move || {
                let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                    return;
                };
                let _ = sock.set_multicast_ttl_v4(1);
                let dest = SocketAddrV4::new(MCAST_ADDR, MCAST_PORT);
                let name = crate::shim::computer_name();
                loop {
                    let (_, s) = *inner.summary.lock().unwrap();
                    let payload = serde_json::json!({
                        "v": 1,
                        "id": inner.instance_id,
                        "name": name,
                        "engines": s.engines,
                        "models": s.models,
                        "cpu": (s.cpu.clamp(0.0, 1.0) * 50.0).round() / 50.0,
                        "memfree": (s.memfree.clamp(0.0, 1.0) * 50.0).round() / 50.0,
                    })
                    .to_string();
                    let _ = sock.send_to(payload.as_bytes(), dest);
                    std::thread::sleep(Duration::from_secs(10));
                }
            });
        }

        // Multicast listener (read-only peer discovery on local subnet).
        {
            let inner = inner.clone();
            std::thread::spawn(move || {
                let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MCAST_PORT)) else {
                    return;
                };
                let _ = sock.join_multicast_v4(&MCAST_ADDR, &Ipv4Addr::UNSPECIFIED);
                let mut buf = [0u8; 1024];
                loop {
                    let Ok((n, _)) = sock.recv_from(&mut buf) else {
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    };
                    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&buf[..n]) else {
                        continue;
                    };
                    let Some(id) = val.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
                        continue;
                    };
                    if id == inner.instance_id {
                        continue;
                    }
                    let peer = FleetPeer {
                        id: id.clone(),
                        name: val
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Pulse PC")
                            .to_string(),
                        engines: val.get("engines").and_then(|v| v.as_i64()).unwrap_or(0),
                        models: val.get("models").and_then(|v| v.as_i64()).unwrap_or(0),
                        cpu_fraction: val.get("cpu").and_then(|v| v.as_f64()).unwrap_or(0.0),
                        mem_free_fraction: val.get("memfree").and_then(|v| v.as_f64()).unwrap_or(0.0),
                        updated_at: Instant::now(),
                        updated_epoch: crate::now_epoch_f(),
                    };
                    let mut peers = inner.peers.lock().unwrap();
                    let is_new = !peers.contains_key(&id);
                    if is_new {
                        inner.joins.lock().unwrap().push(format!(
                            "{} joined the fleet — {} engines, {} models.",
                            peer.name, peer.engines, peer.models
                        ));
                    }
                    peers.insert(id, peer);
                }
            });
        }

        fleet
    }

    pub fn set_summary(&self, s: Summary) {
        // Neon 038 R39: an unchanged (quantized) TXT record must
        // not bump the version — the register thread republishes on
        // every version move, so identical summaries were turning
        // into constant DNSServiceUpdateRecord writes.
        let txt = summary_txt(&self.inner.instance_id, &s);
        {
            let mut last = self.inner.last_txt.lock().unwrap();
            if *last == txt {
                return;
            }
            *last = txt;
        }
        let mut guard = self.inner.summary.lock().unwrap();
        guard.0 += 1;
        guard.1 = s;
    }

    /// The 10 s refresh: drain join announcements, prune peers whose
    /// record is older than 45 s (Swift's staleness rule), and
    /// report what changed so the caller can log + emit.
    pub fn refresh(&self) -> Vec<FleetChange> {
        let mut changes = Vec::new();
        for text in self.inner.joins.lock().unwrap().drain(..) {
            changes.push(FleetChange::Joined(text));
        }
        let cutoff = Instant::now() - std::time::Duration::from_secs(45);
        let mut peers = self.inner.peers.lock().unwrap();
        let before = peers.len();
        peers.retain(|_, p| p.updated_at > cutoff);
        if peers.len() != before {
            changes.push(FleetChange::Left);
        }
        changes
    }

    pub fn peers_json(&self) -> String {
        let peers = self.inner.peers.lock().unwrap();
        let mut list: Vec<&FleetPeer> = peers.values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        let parts: Vec<String> = list.iter().map(|p| p.to_json()).collect();
        format!("[{}]", parts.join(","))
    }

    pub fn peer_count(&self) -> usize {
        self.inner.peers.lock().unwrap().len()
    }
}
