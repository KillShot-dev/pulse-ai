//! Windows native process collector, Authenticode code-signing verdicts,
//! and safe process termination for `pulse-processes`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;

use crate::ProcInfo;

const TH32CS_SNAPPROCESS: u32 = 0x00000002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const PROCESS_TERMINATE: u32 = 0x0001;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: u32 = 1;
const INVALID_HANDLE_VALUE: isize = -1;
// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const FILETIME_UNIX_DIFF_100NS: u64 = 116_444_736_000_000_000;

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
    fn to_unix_secs(self) -> u64 {
        let ticks = self.as_u64();
        ticks.saturating_sub(FILETIME_UNIX_DIFF_100NS) / 10_000_000
    }
    fn to_secs(self) -> f64 {
        self.as_u64() as f64 / 10_000_000.0
    }
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[repr(C)]
struct TokenUser {
    user: SidAndAttributes,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
    fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn GetProcessTimes(
        process: isize,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn K32GetProcessMemoryInfo(
        process: isize,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
    fn QueryFullProcessImageNameW(
        process: isize,
        flags: u32,
        exe_name: *mut u16,
        size: *mut u32,
    ) -> i32;
    fn TerminateProcess(process: isize, exit_code: u32) -> i32;
    fn GetLastError() -> u32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
    fn GetTokenInformation(
        token: isize,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
    fn LookupAccountSidW(
        system_name: *const u16,
        sid: *mut c_void,
        name: *mut u16,
        cch_name: *mut u32,
        domain: *mut u16,
        cch_domain: *mut u32,
        use_type: *mut u32,
    ) -> i32;
}

fn utf16_z(buf: &[u16]) -> String {
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..nul])
}

fn process_image_path(handle: isize) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn process_owner_name(handle: isize) -> Option<String> {
    let mut token: isize = 0;
    if unsafe { OpenProcessToken(handle, TOKEN_QUERY, &mut token) } == 0 || token == 0 {
        return None;
    }
    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 4096 {
        unsafe { CloseHandle(token) };
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            buf.as_mut_ptr() as *mut c_void,
            needed,
            &mut needed,
        )
    };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return None;
    }
    let tu = unsafe { &*(buf.as_ptr() as *const TokenUser) };
    let mut name = [0u16; 256];
    let mut cch_name = name.len() as u32;
    let mut domain = [0u16; 256];
    let mut cch_domain = domain.len() as u32;
    let mut use_type: u32 = 0;
    let ok = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            tu.user.sid,
            name.as_mut_ptr(),
            &mut cch_name,
            domain.as_mut_ptr(),
            &mut cch_domain,
            &mut use_type,
        )
    };
    if ok == 0 || cch_name == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&name[..cch_name as usize]))
}

pub fn pid_path_pub(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if h == 0 {
        return None;
    }
    let path = process_image_path(h);
    unsafe { CloseHandle(h) };
    path
}

pub fn pid_uid_start(pid: i32) -> Option<(u32, u64)> {
    if pid <= 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if h == 0 {
        return None;
    }
    let (mut c, mut e, mut k, mut u) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    let ok = unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) };
    unsafe { CloseHandle(h) };
    if ok == 0 {
        None
    } else {
        Some((0, c.to_unix_secs()))
    }
}

pub struct Collector {
    prev_cpu: HashMap<i32, f64>,
    prev_at: HashMap<i32, Instant>,
    identity_cache: HashMap<(i32, u64), (Option<String>, String)>,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Self {
        Collector {
            prev_cpu: HashMap::new(),
            prev_at: HashMap::new(),
            identity_cache: HashMap::new(),
        }
    }

    fn collect_inner(&mut self) -> Vec<ProcInfo> {
        let now = Instant::now();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap == 0 {
            return Vec::new();
        }
        let mut entry = ProcessEntry32W {
            dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0u16; 260],
        };
        let mut out = Vec::new();
        if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
            loop {
                let pid = entry.th32_process_id as i32;
                let ppid = entry.th32_parent_process_id as i32;
                if pid > 0 {
                    let name = utf16_z(&entry.sz_exe_file);
                    let thread_count = entry.cnt_threads as i32;
                    let mut resident: u64 = 0;
                    let mut user_secs = 0.0;
                    let mut sys_secs = 0.0;
                    let mut total_cpu = 0.0;
                    let mut cpu_percent = 0.0;
                    let mut start_epoch: u64 = 0;
                    let mut path: Option<String> = None;
                    let mut user = "SYSTEM".to_string();

                    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
                    if h != 0 {
                        let mut c = FileTime::default();
                        let mut e = FileTime::default();
                        let mut k = FileTime::default();
                        let mut u = FileTime::default();
                        if unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0 {
                            start_epoch = c.to_unix_secs();
                            user_secs = u.to_secs();
                            sys_secs = k.to_secs();
                            total_cpu = user_secs + sys_secs;
                            if let (Some(&prev), Some(&prev_t)) =
                                (self.prev_cpu.get(&pid), self.prev_at.get(&pid))
                            {
                                let wall = now.duration_since(prev_t).as_secs_f64();
                                if wall > 0.0 {
                                    cpu_percent = ((total_cpu - prev) / wall * 100.0).max(0.0);
                                }
                            }
                            self.prev_cpu.insert(pid, total_cpu);
                            self.prev_at.insert(pid, now);
                        }
                        let mut pmc = ProcessMemoryCounters {
                            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                            ..Default::default()
                        };
                        if unsafe {
                            K32GetProcessMemoryInfo(
                                h,
                                &mut pmc,
                                std::mem::size_of::<ProcessMemoryCounters>() as u32,
                            )
                        } != 0
                        {
                            resident = pmc.working_set_size as u64;
                        }
                        if start_epoch > 0 {
                            if let Some((cp, cu)) = self.identity_cache.get(&(pid, start_epoch)) {
                                path = cp.clone();
                                user = cu.clone();
                            } else {
                                path = process_image_path(h);
                                user = process_owner_name(h).unwrap_or_else(|| "SYSTEM".to_string());
                                self.identity_cache
                                    .insert((pid, start_epoch), (path.clone(), user.clone()));
                            }
                        } else {
                            path = process_image_path(h);
                            user = process_owner_name(h).unwrap_or_else(|| "SYSTEM".to_string());
                        }
                        unsafe { CloseHandle(h) };
                    }

                    out.push(ProcInfo {
                        pid,
                        ppid,
                        name,
                        path,
                        cpu_percent,
                        resident_bytes: resident,
                        lifetime_cpu_seconds: total_cpu,
                        user_cpu_seconds: user_secs,
                        system_cpu_seconds: sys_secs,
                        thread_count,
                        uid: 0,
                        user,
                        start_epoch,
                    });
                }
                if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }
        unsafe { CloseHandle(snap) };
        let live: std::collections::HashSet<i32> = out.iter().map(|p| p.pid).collect();
        self.prev_cpu.retain(|pid, _| live.contains(pid));
        self.prev_at.retain(|pid, _| live.contains(pid));
        self.identity_cache.retain(|(pid, _), _| live.contains(pid));
        out
    }

    pub fn collect(&mut self) -> Vec<ProcInfo> {
        let mut out = self.collect_inner();
        out.sort_by(|a, b| {
            b.cpu_percent
                .partial_cmp(&a.cpu_percent)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    pub fn collect_top(&mut self, n: usize) -> (Vec<ProcInfo>, usize) {
        let mut out = self.collect_inner();
        let total = out.len();
        if n == 0 {
            return (Vec::new(), total);
        }
        if out.len() > n {
            let cmp = |a: &ProcInfo, b: &ProcInfo| {
                b.cpu_percent
                    .partial_cmp(&a.cpu_percent)
                    .unwrap_or(std::cmp::Ordering::Equal)
            };
            out.select_nth_unstable_by(n - 1, cmp);
            out.truncate(n);
            out.sort_by(cmp);
        } else {
            out.sort_by(|a, b| {
                b.cpu_percent
                    .partial_cmp(&a.cpu_percent)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        (out, total)
    }
}

pub fn terminate_windows_pid(pid: i32, expected_start_epoch: u64) -> Result<(), (String, String)> {
    if pid <= 4 {
        return Err((
            "refused".into(),
            "Pulse never terminates Windows System processes (PID <= 4).".into(),
        ));
    }
    if pid == std::process::id() as i32 {
        return Err((
            "refused".into(),
            "That's Pulse AI itself — quit from the window or system tray instead.".into(),
        ));
    }
    // Re-read start time before opening with PROCESS_TERMINATE to guard against PID reuse.
    if expected_start_epoch != 0 {
        if let Some((_, start_now)) = pid_uid_start(pid) {
            if (start_now as i64 - expected_start_epoch as i64).abs() > 2 {
                return Err(("noSuchProcess".into(), "The process already exited.".into()));
            }
        }
    }
    let h = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid as u32) };
    if h == 0 {
        let err = unsafe { GetLastError() };
        if err == 5 {
            return Err((
                "notPermitted".into(),
                "Access denied — this process is protected or owned by another account.".into(),
            ));
        }
        return Err(("noSuchProcess".into(), format!("Could not open process (Win32 error {err}).")));
    }
    let ok = unsafe { TerminateProcess(h, 1) };
    let err = unsafe { GetLastError() };
    unsafe { CloseHandle(h) };
    if ok != 0 {
        Ok(())
    } else if err == 5 {
        Err((
            "notPermitted".into(),
            "Access denied — Windows did not allow terminating this process.".into(),
        ))
    } else {
        Err(("failed".into(), format!("TerminateProcess failed (Win32 error {err}).")))
    }
}

// ---------------------------------------------------------------------------
// Authenticode code-signing verdicts (WinVerifyTrust + CryptQueryObject)
// ---------------------------------------------------------------------------

pub mod verdict {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    pub enum Notarization {
        Notarized,
        NotNotarized,
        AdHocOrUnsigned,
        AppleSystem,
        Unknown,
    }

    impl Notarization {
        pub fn label(&self) -> &'static str {
            match self {
                Notarization::Notarized => "Authenticode verified",
                Notarization::NotNotarized => "Signature untrusted",
                Notarization::AdHocOrUnsigned => "Unsigned",
                Notarization::AppleSystem => "Windows system code",
                Notarization::Unknown => "Unknown",
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct Verdict {
        pub is_signed: bool,
        pub identifier: Option<String>,
        pub team_id: Option<String>,
        pub authority_chain: Vec<String>,
        pub designated_requirement: Option<String>,
        pub is_apple_system: bool,
        pub is_hardened_runtime: bool,
        pub notarization: Notarization,
        pub safe_to_quit: Option<bool>,
        pub safe_to_quit_reasons: Vec<String>,
        pub summary: String,
    }

    impl Verdict {
        fn unsigned(summary: &str) -> Verdict {
            Verdict {
                is_signed: false,
                identifier: None,
                team_id: None,
                authority_chain: Vec::new(),
                designated_requirement: None,
                is_apple_system: false,
                is_hardened_runtime: false,
                notarization: Notarization::AdHocOrUnsigned,
                safe_to_quit: None,
                safe_to_quit_reasons: vec!["No Authenticode signature to verify.".into()],
                summary: summary.to_string(),
            }
        }

        pub fn to_json(&self) -> String {
            let opt = |o: &Option<String>| match o {
                Some(s) => format!("\"{}\"", crate::json_esc(s)),
                None => "null".to_string(),
            };
            let chain: Vec<String> = self
                .authority_chain
                .iter()
                .map(|s| format!("\"{}\"", crate::json_esc(s)))
                .collect();
            let reasons: Vec<String> = self
                .safe_to_quit_reasons
                .iter()
                .map(|s| format!("\"{}\"", crate::json_esc(s)))
                .collect();
            let stq = match self.safe_to_quit {
                Some(true) => "true",
                Some(false) => "false",
                None => "null",
            };
            format!(
                "{{\"is_signed\":{},\"identifier\":{},\"team_id\":{},\"authority_chain\":[{}],\"designated_requirement\":{},\"is_apple_system\":{},\"is_hardened_runtime\":{},\"notarization\":\"{}\",\"safe_to_quit\":{},\"safe_to_quit_reasons\":[{}],\"summary\":\"{}\"}}",
                self.is_signed,
                opt(&self.identifier),
                opt(&self.team_id),
                chain.join(","),
                opt(&self.designated_requirement),
                self.is_apple_system,
                self.is_hardened_runtime,
                self.notarization.label(),
                stq,
                reasons.join(","),
                crate::json_esc(&self.summary),
            )
        }
    }

    #[repr(C)]
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    #[repr(C)]
    struct WinTrustFileInfo {
        cb_struct: u32,
        pcwsz_file_path: *const u16,
        h_file: isize,
        pg_known_subject: *const Guid,
    }

    #[repr(C)]
    struct WinTrustData {
        cb_struct: u32,
        p_policy_callback_data: *mut c_void,
        p_sip_client_data: *mut c_void,
        dw_ui_choice: u32,
        fdw_revocation_checks: u32,
        dw_union_choice: u32,
        p_file: *mut WinTrustFileInfo,
        dw_state_action: u32,
        h_wvt_state_data: isize,
        pwsz_url_reference: *const u16,
        dw_prov_flags: u32,
        dw_ui_context: u32,
        p_signature_settings: *mut c_void,
    }

    #[link(name = "wintrust")]
    extern "system" {
        fn WinVerifyTrust(hwnd: isize, action_id: *mut Guid, data: *mut c_void) -> i32;
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptQueryObject(
            object_type: u32,
            object: *const c_void,
            expected_content_type_flags: u32,
            expected_format_type_flags: u32,
            flags: u32,
            msg_and_cert_encoding_type: *mut u32,
            content_type: *mut u32,
            format_type: *mut u32,
            cert_store: *mut *mut c_void,
            msg: *mut *mut c_void,
            context: *mut *const c_void,
        ) -> i32;
        fn CertEnumCertificatesInStore(
            cert_store: *mut c_void,
            prev_cert: *const c_void,
        ) -> *const c_void;
        fn CertGetNameStringW(
            cert_context: *const c_void,
            name_type: u32,
            flags: u32,
            type_para: *mut c_void,
            name_string: *mut u16,
            cch_name_string: u32,
        ) -> u32;
        fn CertCloseStore(cert_store: *mut c_void, flags: u32) -> i32;
        fn CryptMsgClose(msg: *mut c_void) -> i32;
    }

    fn verify_authenticode(wide_path: &[u16]) -> i32 {
        // WINTRUST_ACTION_GENERIC_VERIFY_V2 {00AAC56B-CD44-11d0-8CC2-00C04FC295EE}
        let mut action = Guid {
            d1: 0x00AAC56B,
            d2: 0xCD44,
            d3: 0x11D0,
            d4: [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE],
        };
        let mut file_info = WinTrustFileInfo {
            cb_struct: std::mem::size_of::<WinTrustFileInfo>() as u32,
            pcwsz_file_path: wide_path.as_ptr(),
            h_file: 0,
            pg_known_subject: std::ptr::null(),
        };
        let mut data = WinTrustData {
            cb_struct: std::mem::size_of::<WinTrustData>() as u32,
            p_policy_callback_data: std::ptr::null_mut(),
            p_sip_client_data: std::ptr::null_mut(),
            dw_ui_choice: 2,          // WTD_UI_NONE
            fdw_revocation_checks: 0, // WTD_REVOKE_NONE (fast offline)
            dw_union_choice: 1,       // WTD_CHOICE_FILE
            p_file: &mut file_info,
            dw_state_action: 1, // WTD_STATEACTION_VERIFY
            h_wvt_state_data: 0,
            pwsz_url_reference: std::ptr::null(),
            dw_prov_flags: 0x00000100, // WTD_CACHE_ONLY_URL_RETRIEVAL
            dw_ui_context: 0,
            p_signature_settings: std::ptr::null_mut(),
        };
        let status = unsafe {
            WinVerifyTrust(INVALID_HANDLE_VALUE, &mut action, &mut data as *mut _ as *mut c_void)
        };
        // Close state handle cleanly
        data.dw_state_action = 2; // WTD_STATEACTION_CLOSE
        unsafe {
            let _ = WinVerifyTrust(
                INVALID_HANDLE_VALUE,
                &mut action,
                &mut data as *mut _ as *mut c_void,
            );
        }
        status
    }

    fn extract_cert_subjects(wide_path: &[u16]) -> Vec<String> {
        let mut store: *mut c_void = std::ptr::null_mut();
        let mut msg: *mut c_void = std::ptr::null_mut();
        let ok = unsafe {
            CryptQueryObject(
                1, // CERT_QUERY_OBJECT_FILE
                wide_path.as_ptr() as *const c_void,
                (1 << 10) | (1 << 11), // PKCS7_SIGNED_EMBED | PKCS7_SIGNED
                2,                     // CERT_QUERY_FORMAT_FLAG_BINARY
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut store,
                &mut msg,
                std::ptr::null_mut(),
            )
        };
        let mut subjects = Vec::new();
        if ok != 0 && !store.is_null() {
            let mut cert = std::ptr::null();
            loop {
                cert = unsafe { CertEnumCertificatesInStore(store, cert) };
                if cert.is_null() {
                    break;
                }
                let mut buf = [0u16; 256];
                let len = unsafe {
                    CertGetNameStringW(
                        cert,
                        4, // CERT_NAME_SIMPLE_DISPLAY_TYPE
                        0,
                        std::ptr::null_mut(),
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                    )
                };
                if len > 1 {
                    let s = String::from_utf16_lossy(&buf[..(len - 1) as usize]);
                    if !s.is_empty() && !subjects.contains(&s) {
                        subjects.push(s);
                    }
                }
            }
        }
        if !store.is_null() {
            unsafe { CertCloseStore(store, 0) };
        }
        if !msg.is_null() {
            unsafe { CryptMsgClose(msg) };
        }
        subjects
    }

    pub fn verdict_for_path(path: &str) -> Verdict {
        let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let trust_rc = verify_authenticode(&wide_path);
        let certs = extract_cert_subjects(&wide_path);
        let lower = path.to_ascii_lowercase();
        let in_windows_dir = lower.starts_with("c:\\windows\\");
        let is_ms_signed = trust_rc == 0
            && certs
                .iter()
                .any(|c| c.contains("Microsoft Windows") || c.contains("Microsoft Corporation"));
        let is_os = in_windows_dir && (is_ms_signed || trust_rc == 0);

        if trust_rc != 0 && certs.is_empty() {
            let mut v = Verdict::unsigned(if in_windows_dir {
                "Windows catalog-signed or protected system binary."
            } else {
                "Unsigned executable (no Authenticode signature)."
            });
            if in_windows_dir {
                v.is_apple_system = true;
                v.notarization = Notarization::AppleSystem;
                v.safe_to_quit = Some(false);
                v.safe_to_quit_reasons =
                    vec!["Located inside C:\\Windows — terminating may destabilise Windows.".into()];
            }
            return v;
        }

        let publisher = certs.first().cloned();
        let verified = trust_rc == 0;
        let notarization = if is_os {
            Notarization::AppleSystem
        } else if verified {
            Notarization::Notarized
        } else {
            Notarization::NotNotarized
        };
        let (safe_to_quit, reasons) = if is_os {
            (
                Some(false),
                vec!["Part of Windows OS — terminating may destabilise the system.".into()],
            )
        } else if verified {
            (
                Some(true),
                vec!["Authenticode signature verified by Windows trust store.".into()],
            )
        } else {
            (
                None,
                vec!["Signature present but did not verify offline against the Windows trust store.".into()],
            )
        };
        let summary = if is_os {
            "Part of Microsoft Windows, verified by Windows Trust.".to_string()
        } else if let Some(pub_name) = &publisher {
            format!("Signed by {pub_name}. {}.", notarization.label())
        } else {
            format!("{}.", notarization.label())
        };

        Verdict {
            is_signed: true,
            identifier: path.rsplit('\\').next().map(|s| s.to_string()),
            team_id: publisher,
            authority_chain: certs,
            designated_requirement: None,
            is_apple_system: is_os,
            is_hardened_runtime: verified,
            notarization,
            safe_to_quit,
            safe_to_quit_reasons: reasons,
            summary,
        }
    }

    pub fn verdict_for_pid(pid: i32) -> Verdict {
        match pid_path_pub(pid) {
            Some(path) => verdict_for_path(&path),
            None => Verdict::unsigned(&format!(
                "Could not read executable path for PID {pid} (protected or system process)."
            )),
        }
    }
}
