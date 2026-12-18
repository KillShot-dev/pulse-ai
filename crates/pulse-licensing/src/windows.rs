//! Windows native machine identity, Microsoft Store MSIX detection, and
//! Windows Credential Manager storage for `pulse-licensing`.

use std::ffi::c_void;

const HKEY_LOCAL_MACHINE: isize = 0x80000002u32 as isize;
const RRF_RT_REG_SZ: u32 = 0x00000002;
const CRED_TYPE_GENERIC: u32 = 1;
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;

#[repr(C)]
struct CredentialW {
    flags: u32,
    cred_type: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written_low: u32,
    last_written_high: u32,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        hkey: isize,
        sub_key: *const u16,
        value: *const u16,
        flags: u32,
        pdw_type: *mut u32,
        pv_data: *mut c_void,
        pcb_data: *mut u32,
    ) -> i32;
    fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
    fn CredReadW(
        target_name: *const u16,
        cred_type: u32,
        flags: u32,
        credential: *mut *mut CredentialW,
    ) -> i32;
    fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
    fn CredFree(buffer: *mut c_void);
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
    fn GetCurrentPackageFullName(length: *mut u32, full_name: *mut u16) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns true when running inside a Microsoft Store / MSIX package identity.
pub fn is_microsoft_store_packaged() -> bool {
    let mut len: u32 = 0;
    let rc = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
    // ERROR_INSUFFICIENT_BUFFER (122) means the app HAS a package full name;
    // APPMODEL_ERROR_NO_PACKAGE (15700) means unpackaged desktop binary.
    rc == 122 || (rc == 0 && len > 0)
}

/// Reads Windows' stable `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid`.
pub fn machine_id() -> String {
    let subkey = wide("SOFTWARE\\Microsoft\\Cryptography");
    let val = wide("MachineGuid");
    let mut size: u32 = 256;
    let mut buf = vec![0u16; 128];
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if rc != 0 {
        return String::new();
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..nul]).trim().to_string()
}

pub mod keychain {
    use super::*;

    fn target(service: &str, account: &str) -> Vec<u16> {
        wide(&format!("{service}/{account}"))
    }

    pub fn store(service: &str, account: &str, data: &[u8]) -> Result<(), i32> {
        let mut tgt = target(service, account);
        let mut user = wide(account);
        let mut blob = data.to_vec();
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: tgt.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written_low: 0,
            last_written_high: 0,
            credential_blob_size: blob.len() as u32,
            credential_blob: blob.as_mut_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok != 0 {
            Ok(())
        } else {
            Err(unsafe { GetLastError() as i32 })
        }
    }

    pub fn load(service: &str, account: &str) -> Option<Vec<u8>> {
        let tgt = target(service, account);
        let mut ptr: *mut CredentialW = std::ptr::null_mut();
        let ok = unsafe { CredReadW(tgt.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 || ptr.is_null() {
            return None;
        }
        let out = unsafe {
            let c = &*ptr;
            if c.credential_blob.is_null() || c.credential_blob_size == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.credential_blob, c.credential_blob_size as usize)
                    .to_vec()
            }
        };
        unsafe { CredFree(ptr as *mut c_void) };
        Some(out)
    }

    pub fn delete(service: &str, account: &str) -> Result<(), i32> {
        let tgt = target(service, account);
        let ok = unsafe { CredDeleteW(tgt.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok != 0 {
            Ok(())
        } else {
            let err = unsafe { GetLastError() };
            // ERROR_NOT_FOUND (1168) is idempotent success, matching macOS errSecItemNotFound.
            if err == 1168 {
                Ok(())
            } else {
                Err(err as i32)
            }
        }
    }
}
