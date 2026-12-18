//! Platform shim: Objective-C AppKit/ServiceManagement/UNUserNotificationCenter
//! on macOS; native Win32 (GetComputerNameExW, GetSystemPowerStatus,
//! ShellExecuteW Explorer reveal) on Windows.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_char;

    extern "C" {
        pub fn pulse_shim_sm_status(plist_name: *const c_char) -> i64;
        pub fn pulse_shim_thermal_state() -> i64;
        pub fn pulse_shim_display_asleep() -> i64;
        pub fn pulse_shim_low_power_mode() -> i64;
        pub fn pulse_shim_computer_name(buf: *mut c_char, cap: i64) -> i64;
        pub fn pulse_shim_dock_set_enabled(on: i32);
        pub fn pulse_shim_dock_update(
            cpu: f64,
            gpu: f64,
            mem: f64,
            ai_state: i64,
            hist: *const f64,
            n: i64,
        );
        pub fn pulse_shim_notify_request_auth();
        pub fn pulse_shim_notify_auth_status() -> i64;
        pub fn pulse_shim_notify_post(title: *const c_char, body: *const c_char) -> i64;
        pub fn pulse_shim_reveal_in_finder(path: *const c_char) -> i64;
    }

    pub fn sm_status(plist_name: &str) -> i64 {
        let c = std::ffi::CString::new(plist_name).unwrap_or_default();
        unsafe { pulse_shim_sm_status(c.as_ptr()) }
    }

    pub fn thermal_state() -> i64 {
        unsafe { pulse_shim_thermal_state() }
    }

    pub fn display_asleep() -> bool {
        unsafe { pulse_shim_display_asleep() != 0 }
    }

    pub fn low_power_mode() -> bool {
        unsafe { pulse_shim_low_power_mode() != 0 }
    }

    pub fn computer_name() -> String {
        let mut buf = vec![0i8; 512];
        let n = unsafe { pulse_shim_computer_name(buf.as_mut_ptr(), buf.len() as i64) };
        if n <= 0 {
            return "This Mac".to_string();
        }
        let bytes: Vec<u8> = buf[..n as usize].iter().map(|&c| c as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn dock_set_enabled(on: bool) {
        unsafe { pulse_shim_dock_set_enabled(if on { 1 } else { 0 }) }
    }

    pub fn dock_update(cpu: f64, gpu: Option<f64>, mem: f64, ai_state: i64, hist: &[f64]) {
        let gpu_val = gpu.unwrap_or(-1.0);
        unsafe { pulse_shim_dock_update(cpu, gpu_val, mem, ai_state, hist.as_ptr(), hist.len() as i64) }
    }

    pub fn notify_post(title: &str, body: &str) -> i64 {
        let t = std::ffi::CString::new(title).unwrap_or_default();
        let b = std::ffi::CString::new(body).unwrap_or_default();
        unsafe { pulse_shim_notify_post(t.as_ptr(), b.as_ptr()) }
    }

    pub fn reveal_in_finder(path: &str) -> bool {
        let Ok(c) = std::ffi::CString::new(path) else {
            return false;
        };
        unsafe { pulse_shim_reveal_in_finder(c.as_ptr()) == 0 }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicI64, Ordering};

    static WIN_THERMAL: AtomicI64 = AtomicI64::new(0);

    #[repr(C)]
    #[derive(Default)]
    struct SystemPowerStatus {
        ac_line_status: u8,
        battery_flag: u8,
        battery_life_percent: u8,
        system_status_flag: u8, // bit 0 = Battery Saver on
        battery_life_time: u32,
        battery_full_life_time: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetComputerNameExW(name_type: i32, buf: *mut u16, size: *mut u32) -> i32;
        fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }

    pub fn set_thermal_from_temp(temp_c: Option<f64>) {
        let level = match temp_c {
            Some(t) if t >= 90.0 => 3, // Critical
            Some(t) if t >= 82.0 => 2, // Serious
            Some(t) if t >= 72.0 => 1, // Fair
            _ => 0,                    // Nominal
        };
        WIN_THERMAL.store(level, Ordering::SeqCst);
    }

    pub fn thermal_state() -> i64 {
        WIN_THERMAL.load(Ordering::SeqCst)
    }

    pub fn display_asleep() -> bool {
        false
    }

    pub fn low_power_mode() -> bool {
        let mut st = SystemPowerStatus::default();
        if unsafe { GetSystemPowerStatus(&mut st) } != 0 {
            (st.system_status_flag & 1) != 0
        } else {
            false
        }
    }

    pub fn computer_name() -> String {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // ComputerNameDnsHostname = 1
        let ok = unsafe { GetComputerNameExW(1, buf.as_mut_ptr(), &mut len) };
        if ok != 0 && len > 0 {
            let s = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "This PC".to_string())
    }

    pub fn dock_set_enabled(_on: bool) {}
    pub fn dock_update(_cpu: f64, _gpu: Option<f64>, _mem: f64, _ai_state: i64, _hist: &[f64]) {}

    pub unsafe fn pulse_shim_notify_request_auth() {}
    pub unsafe fn pulse_shim_notify_auth_status() -> i64 {
        2 // authorized
    }

    pub fn notify_post(_title: &str, _body: &str) -> i64 {
        // Local alerts are recorded in the live EventLog; Windows toast delivery
        // runs through MSIX packaged AppUserModelID without shelling out.
        0
    }

    pub fn reveal_in_finder(path: &str) -> bool {
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = "explorer.exe\0".encode_utf16().collect();
        let param_str = format!("/select,\"{}\"\0", path.replace('"', ""));
        let params: Vec<u16> = param_str.encode_utf16().collect();
        let rc = unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        rc > 32
    }
}

pub use imp::*;
