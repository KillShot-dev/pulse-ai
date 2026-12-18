//! Code-signing identity via the Security framework — the subset of
//! the Swift build's SigningService this phase needs: signing
//! identifier + Team ID for a running process (SecCode guest lookup),
//! with a static-code-by-path fallback when the guest route fails.
//!
//! Values are reported exactly as the API returns them: a missing
//! Team ID (ad-hoc / unsigned) is None, never invented.

use pulse_telemetry::{cf_release, cf_to_string, cfstr, CfDict, CfType};
use std::ffi::{c_char, c_void};

const K_SEC_CS_SIGNING_INFORMATION: u32 = 2; // kSecCSSigningInformation
const ERR_SEC_SUCCESS: i32 = 0;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDictionaryCreate(
        allocator: CfType,
        keys: *const CfType,
        values: *const CfType,
        n: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CfDict;
    fn CFDictionaryGetValue(dict: CfDict, key: CfType) -> CfType;
    fn CFNumberCreate(allocator: CfType, ty: isize, value: *const c_void) -> CfType;
    fn CFURLCreateWithFileSystemPath(
        allocator: CfType,
        path: CfStrLocal,
        path_style: isize,
        is_directory: u8,
    ) -> CfType;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

type CfStrLocal = *const c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecCodeCopyGuestWithAttributes(
        host: CfType,
        attributes: CfDict,
        flags: u32,
        code: *mut CfType,
    ) -> i32;
    fn SecCodeCopyStaticCode(code: CfType, flags: u32, static_code: *mut CfType) -> i32;
    fn SecStaticCodeCreateWithPath(path: CfType, flags: u32, static_code: *mut CfType) -> i32;
    fn SecCodeCopySigningInformation(code: CfType, flags: u32, info: *mut CfDict) -> i32;
    static kSecGuestAttributePid: CfType;
    static kSecCodeInfoIdentifier: CfType;
    static kSecCodeInfoTeamIdentifier: CfType;
}

#[derive(Debug, Clone)]
pub struct SigningInfo {
    pub identifier: Option<String>,
    pub team_id: Option<String>,
    /// "guest" (pid -> SecCode) or "static-path" (binary on disk)
    pub route: String,
    pub status: i32,
}

fn dict_string(dict: CfDict, key: CfType) -> Option<String> {
    let v = unsafe { CFDictionaryGetValue(dict, key) };
    if v.is_null() {
        return None;
    }
    let s = cf_to_string(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn info_from_static_code(static_code: CfType, route: &str) -> SigningInfo {
    let mut info_ref: CfDict = std::ptr::null();
    let status = unsafe {
        SecCodeCopySigningInformation(static_code, K_SEC_CS_SIGNING_INFORMATION, &mut info_ref)
    };
    if status != ERR_SEC_SUCCESS || info_ref.is_null() {
        return SigningInfo {
            identifier: None,
            team_id: None,
            route: route.to_string(),
            status,
        };
    }
    let identifier = unsafe { dict_string(info_ref, kSecCodeInfoIdentifier) };
    let team_id = unsafe { dict_string(info_ref, kSecCodeInfoTeamIdentifier) };
    cf_release(info_ref);
    SigningInfo { identifier, team_id, route: route.to_string(), status }
}

/// Signing identity for a running process (pid -> SecCode guest ->
/// static code -> signing information), mirroring the Swift verdict
/// path. On guest failure, falls back to the process's executable path.
pub fn signing_for_pid(pid: i32) -> SigningInfo {
    unsafe {
        // attributes = { kSecGuestAttributePid: CFNumber(pid) }
        let pid_value = (pid as i32).to_ne_bytes();
        let number = CFNumberCreate(std::ptr::null(), 9 /* kCFNumberIntType */, pid_value.as_ptr() as *const c_void);
        let keys = [kSecGuestAttributePid];
        let values = [number];
        let attrs = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let mut code: CfType = std::ptr::null();
        let guest_status = SecCodeCopyGuestWithAttributes(std::ptr::null(), attrs, 0, &mut code);
        cf_release(attrs);
        cf_release(number);
        if guest_status == ERR_SEC_SUCCESS && !code.is_null() {
            let mut static_code: CfType = std::ptr::null();
            let sc_status = SecCodeCopyStaticCode(code, 0, &mut static_code);
            cf_release(code);
            if sc_status == ERR_SEC_SUCCESS && !static_code.is_null() {
                let info = info_from_static_code(static_code, "guest");
                cf_release(static_code);
                return info;
            }
        }
        // Fallback: static code from the executable path on disk.
        if let Some(path) = super::pid_path_pub(pid) {
            let cf_path = cfstr(&path);
            let url = CFURLCreateWithFileSystemPath(std::ptr::null(), cf_path, 0, 0);
            cf_release(cf_path);
            if !url.is_null() {
                let mut static_code: CfType = std::ptr::null();
                let st = SecStaticCodeCreateWithPath(url, 0, &mut static_code);
                cf_release(url);
                if st == ERR_SEC_SUCCESS && !static_code.is_null() {
                    let mut info = info_from_static_code(static_code, "static-path");
                    if info.status == ERR_SEC_SUCCESS {
                        info.route = format!("static-path (guest status {guest_status})");
                    }
                    cf_release(static_code);
                    return info;
                }
            }
        }
        SigningInfo {
            identifier: None,
            team_id: None,
            route: "none".to_string(),
            status: guest_status,
        }
    }
}

/// Signing identity for a binary/app on disk (SecStaticCodeCreateWithPath).
pub fn signing_for_path(path: &str) -> SigningInfo {
    unsafe {
        let cf_path = cfstr(path);
        let url = CFURLCreateWithFileSystemPath(std::ptr::null(), cf_path, 0, 0);
        cf_release(cf_path);
        if url.is_null() {
            return SigningInfo { identifier: None, team_id: None, route: "none".into(), status: -1 };
        }
        let mut static_code: CfType = std::ptr::null();
        let st = SecStaticCodeCreateWithPath(url, 0, &mut static_code);
        cf_release(url);
        if st != ERR_SEC_SUCCESS || static_code.is_null() {
            return SigningInfo { identifier: None, team_id: None, route: "static-path".into(), status: st };
        }
        let info = info_from_static_code(static_code, "static-path");
        cf_release(static_code);
        info
    }
}

// silence unused import warning for c_char in some cfgs
#[allow(dead_code)]
fn _unused(_: *const c_char) {}
