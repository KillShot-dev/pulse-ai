//! pulse-licensing — Ed25519-signed serial verification for Pulse AI
//! (Phase 2). A byte-compatible Rust port of the Swift build's
//! SignedSerial.swift (the reference of record), which is itself the
//! counterpart of the host-side issuer (generate-pulse-license.py /
//! signed-serial.mjs). All three must agree byte-for-byte:
//!
//!   Payload (the signed bytes, version 1):
//!     [0]      version = 1
//!     [1]      kind = 1 (LICENSE)
//!     [2:18]   serial ID (UUID bytes)
//!     [18:26]  issued-at, UInt64 big-endian unix seconds
//!     [26:34]  expiry,    UInt64 big-endian unix seconds (0 = perpetual)
//!     [34]     binding flag: 0 = unbound, 1 = bound to a machineId
//!     [35:51]  machine UUID bytes (only when bound)
//!   Wire format: "PU-" + Crockford base32 (no padding) of
//!   payload||signature(64), grouped in 4s with dashes.
//!
//! Verification order: parse (malformed) -> version -> signature ->
//! expiry. This mirrors the Swift verifier EXCEPT for machine binding:
//! the payload's binding claim is still parsed (byte compatibility
//! with issued bound serials) but is NOT enforced — since the owner's
//! Dec 9, 2026 adoption of the emailed-code model, a validly signed
//! serial activates on any machine.
//! There is NO checksum fallback: legacy PU-XXXX-XXXX-XXXX-XXXX serials
//! are malformed here, exactly as in the app.
//!
//! The machine fingerprint is this Mac's IOPlatformUUID — the same value
//! the Swift MachineIdentity reads and bound serials were issued
//! against. It is retained for status reporting (the License pane
//! shows the machine a serial was issued to); it no longer gates
//! activation.

#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_void, CString};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::{is_microsoft_store_packaged, keychain, machine_id};

#[cfg(not(target_os = "windows"))]
pub fn is_microsoft_store_packaged() -> bool {
    false
}

// MARK: - Crockford base32 (Swift codec semantics: case-insensitive,
// separators ignored, O->0 and I/L->1 paste repair)

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn crockford_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for raw in text.chars() {
        let up = raw.to_ascii_uppercase();
        if matches!(up, '-' | ' ' | '\n' | '\t') {
            continue;
        }
        let ch = match up {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let value = CROCKFORD.iter().position(|&a| a as char == ch)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    Some(bytes)
}

// MARK: - Payload + codec

pub const PREFIX: &str = "PU-";
pub const CURRENT_VERSION: u8 = 1;
pub const KIND_LICENSE: u8 = 1;
pub const SIGNATURE_LEN: usize = 64;
pub const PAYLOAD_LEN_UNBOUND: usize = 35;
pub const PAYLOAD_LEN_BOUND: usize = 51;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub version: u8,
    pub serial_id: [u8; 16],
    pub issued_at: u64,
    /// None = perpetual (the product policy for paid licenses).
    pub expiry: Option<u64>,
    /// Some = the serial was issued bound to this machine UUID (raw
    /// bytes). Informational since Dec 9, 2026: parsed and reported,
    /// never enforced (emailed-code model).
    pub machine_uuid: Option<[u8; 16]>,
}

impl Payload {
    pub fn serial_id_string(&self) -> String {
        uuid_string(&self.serial_id)
    }
    pub fn machine_uuid_string(&self) -> Option<String> {
        self.machine_uuid.as_ref().map(uuid_string)
    }
}

pub fn uuid_string(bytes: &[u8; 16]) -> String {
    let h: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h[0..4].join(""),
        h[4..6].join(""),
        h[6..8].join(""),
        h[8..10].join(""),
        h[10..16].join("")
    )
}

/// Parse a UUID string (any case, dashes optional in the standard
/// positions) into its 16 bytes — the same equality Swift's UUID parse
/// gives the machine-binding check.
pub fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn be_u64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64)
}

/// Structure-only parse; a successful parse implies nothing about
/// validity (same contract as the Swift codec).
pub fn parse(serial: &str) -> Option<(Payload, Vec<u8>, Vec<u8>)> {
    let mut text = serial.trim().to_uppercase();
    if let Some(rest) = text.strip_prefix(PREFIX) {
        text = rest.to_string();
    }
    let blob = crockford_decode(&text)?;
    if blob.len() <= SIGNATURE_LEN {
        return None;
    }
    let (payload_data, signature) = blob.split_at(blob.len() - SIGNATURE_LEN);
    if payload_data.len() != PAYLOAD_LEN_UNBOUND && payload_data.len() != PAYLOAD_LEN_BOUND {
        return None;
    }
    if payload_data[1] != KIND_LICENSE {
        return None;
    }
    let bound = payload_data[34];
    if bound == 0 && payload_data.len() != PAYLOAD_LEN_UNBOUND {
        return None;
    }
    if bound == 1 && payload_data.len() != PAYLOAD_LEN_BOUND {
        return None;
    }
    if bound != 0 && bound != 1 {
        return None;
    }
    let mut serial_id = [0u8; 16];
    serial_id.copy_from_slice(&payload_data[2..18]);
    let expiry_raw = be_u64(&payload_data[26..34]);
    let machine_uuid = if bound == 1 {
        let mut m = [0u8; 16];
        m.copy_from_slice(&payload_data[35..51]);
        Some(m)
    } else {
        None
    };
    let payload = Payload {
        version: payload_data[0],
        serial_id,
        issued_at: be_u64(&payload_data[18..26]),
        expiry: if expiry_raw == 0 { None } else { Some(expiry_raw) },
        machine_uuid,
    };
    Some((payload, payload_data.to_vec(), signature.to_vec()))
}

// MARK: - Verification

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    Malformed,
    UnsupportedVersion,
    BadSignature,
    Expired,
    WrongMachine,
}

impl VerifyError {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerifyError::Malformed => "malformed",
            VerifyError::UnsupportedVersion => "unsupportedVersion",
            VerifyError::BadSignature => "badSignature",
            VerifyError::Expired => "expired",
            VerifyError::WrongMachine => "wrongMachine",
        }
    }
}

pub struct Verifier {
    key: ed25519_dalek::VerifyingKey,
}

/// Production license-signing public key (raw 32 bytes) — the same key
/// embedded in the Swift app (there as base64
/// "gd1/P1qYDP1qSqXDs4krOhgeb7qlTPZPvxA8UZf8Zog="). SHA-256 of the raw
/// key: 50f0852b14398980eb6612a1522514941b944df1f325ca0717a091ed3415f7c6.
pub const PRODUCTION_PUBLIC_KEY: [u8; 32] = [
    0x81, 0xdd, 0x7f, 0x3f, 0x5a, 0x98, 0x0c, 0xfd, 0x6a, 0x4a, 0xa5, 0xc3, 0xb3, 0x89, 0x2b, 0x3a,
    0x18, 0x1e, 0x6f, 0xba, 0xa5, 0x4c, 0xf6, 0x4f, 0xbf, 0x10, 0x3c, 0x51, 0x97, 0xfc, 0x66, 0x88,
];

impl Verifier {
    pub fn production() -> Verifier {
        // The embedded key is a compile-time constant known to decode;
        // from_bytes can only fail on a non-point encoding, which this
        // is not (it is the key the production issuer signs with).
        let key = ed25519_dalek::VerifyingKey::from_bytes(&PRODUCTION_PUBLIC_KEY)
            .expect("embedded production public key must be a valid Ed25519 point");
        Verifier { key }
    }

    pub fn from_public_key_bytes(bytes: &[u8; 32]) -> Option<Verifier> {
        ed25519_dalek::VerifyingKey::from_bytes(bytes).ok().map(|key| Verifier { key })
    }

    /// Full verification: parse -> version -> signature -> expiry.
    /// Same order as the Swift SignedSerialVerifier.verify except
    /// that the machine-binding step is GONE: under the emailed-code
    /// model (owner decision, Dec 9, 2026) a validly signed serial
    /// activates on any machine, so the payload's machine claim is
    /// ignored here (it remains available on the returned Payload
    /// for status reporting). The `machine_id` argument is kept for
    /// call-site compatibility and is intentionally unused.
    /// VerifyError::WrongMachine is therefore never returned.
    pub fn verify(&self, serial: &str, _machine_id: &str, now: u64) -> Result<Payload, VerifyError> {
        use ed25519_dalek::Verifier as _;
        let (payload, payload_data, signature) = parse(serial).ok_or(VerifyError::Malformed)?;
        if payload.version != CURRENT_VERSION {
            return Err(VerifyError::UnsupportedVersion);
        }
        let sig_arr: [u8; 64] = signature
            .try_into()
            .map_err(|_| VerifyError::Malformed)?;
        let sig = ed25519_dalek::Signature::from_bytes(&sig_arr);
        if self.key.verify(&payload_data, &sig).is_err() {
            return Err(VerifyError::BadSignature);
        }
        if let Some(expiry) = payload.expiry {
            if now >= expiry {
                return Err(VerifyError::Expired);
            }
        }
        Ok(payload)
    }

    /// Structure + signature only (no expiry / machine checks) — the
    /// Swift parseVerified, used to recognise a genuine-but-expired
    /// serial at restore time.
    pub fn parse_verified(&self, serial: &str) -> Option<Payload> {
        use ed25519_dalek::Verifier as _;
        let (payload, payload_data, signature) = parse(serial)?;
        if payload.version != CURRENT_VERSION {
            return None;
        }
        let sig_arr: [u8; 64] = signature.try_into().ok()?;
        let sig = ed25519_dalek::Signature::from_bytes(&sig_arr);
        if self.key.verify(&payload_data, &sig).is_err() {
            return None;
        }
        Some(payload)
    }
}

// MARK: - Machine identity (IOPlatformUUID via IOKit)

#[cfg(target_os = "macos")]
type CfType = *const c_void;
#[cfg(target_os = "macos")]
type CfStr = *const c_void;
#[cfg(target_os = "macos")]
type CfDict = *const c_void;

#[cfg(target_os = "macos")]
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CfDict;
    fn IOServiceGetMatchingService(main_port: u32, matching: CfDict) -> u32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: CfStr, allocator: CfType, options: u32) -> CfType;
    fn IOObjectRelease(obj: u32) -> i32;
}

/// This Mac's IOPlatformUUID — the value bound serials are issued
/// against, identical to the Swift MachineIdentity.current().
#[cfg(target_os = "macos")]
pub fn machine_id() -> String {
    unsafe {
        let name = CString::new("IOPlatformExpertDevice").unwrap();
        let matching = IOServiceMatching(name.as_ptr());
        if matching.is_null() {
            return String::new();
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return String::new();
        }
        let key = pulse_telemetry::cfstr("IOPlatformUUID");
        let property = IORegistryEntryCreateCFProperty(service, key, std::ptr::null(), 0);
        pulse_telemetry::cf_release(key);
        IOObjectRelease(service);
        if property.is_null() {
            return String::new();
        }
        let s = pulse_telemetry::cf_to_string(property);
        pulse_telemetry::cf_release(property);
        s
    }
}

// MARK: - Keychain (Security framework FFI)

#[cfg(target_os = "macos")]
pub mod keychain {
    use super::{CfDict, CfType};
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDataCreate(allocator: CfType, bytes: *const u8, length: isize) -> CfType;
        fn CFDataGetLength(data: CfType) -> isize;
        fn CFDataGetBytePtr(data: CfType) -> *const u8;
        fn CFDictionaryCreate(
            allocator: CfType,
            keys: *const CfType,
            values: *const CfType,
            n: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CfDict;
        fn CFArrayCreate(
            allocator: CfType,
            values: *const CfType,
            n: isize,
            callbacks: *const c_void,
        ) -> CfType;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCFTypeArrayCallBacks: c_void;
        static kCFBooleanTrue: CfType;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecItemAdd(attributes: CfDict, result: *mut CfType) -> i32;
        fn SecItemCopyMatching(query: CfDict, result: *mut CfType) -> i32;
        fn SecItemDelete(query: CfDict) -> i32;
        fn SecKeychainCreate(
            path: *const std::ffi::c_char,
            password_length: u32,
            password: *const c_void,
            prompt_user: u8,
            initial_access: CfType,
            keychain: *mut CfType,
        ) -> i32;
        fn SecKeychainUnlock(
            keychain: CfType,
            password_length: u32,
            password: *const c_void,
            use_password: u8,
        ) -> i32;
        fn SecKeychainDelete(keychain: CfType) -> i32;
        fn SecKeychainOpen(path: *const std::ffi::c_char, keychain: *mut CfType) -> i32;
        static kSecClass: CfType;
        static kSecAttrService: CfType;
        static kSecAttrAccount: CfType;
        static kSecValueData: CfType;
        static kSecAttrAccessible: CfType;
        static kSecReturnData: CfType;
        static kSecMatchLimit: CfType;
        static kSecUseKeychain: CfType;
        static kSecClassGenericPassword: CfType;
        static kSecMatchLimitOne: CfType;
        static kSecAttrAccessibleWhenUnlockedThisDeviceOnly: CfType;
    }

    /// A dedicated keychain file, for contexts where the default
    /// (login) keychain is not interactable — e.g. a headless SSH
    /// session gets errSecInteractionNotAllowed (-25308) from the
    /// default keychain, while a GUI session (the shipped app) uses it
    /// directly. The SecItem calls are identical; only the target
    /// keychain differs (kSecUseKeychain).
    pub struct KeychainFile {
        pub handle: CfType,
        pub path: String,
    }

    pub fn create_keychain(path: &str, password: &str) -> Result<KeychainFile, i32> {
        let c_path = std::ffi::CString::new(path).map_err(|_| -1)?;
        let mut handle: CfType = std::ptr::null();
        let status = unsafe {
            SecKeychainCreate(
                c_path.as_ptr(),
                password.len() as u32,
                password.as_ptr() as *const c_void,
                0,
                std::ptr::null(),
                &mut handle,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return Err(status);
        }
        let unlock = unsafe {
            SecKeychainUnlock(handle, password.len() as u32, password.as_ptr() as *const c_void, 1)
        };
        if unlock != ERR_SEC_SUCCESS {
            return Err(unlock);
        }
        Ok(KeychainFile { handle, path: path.to_string() })
    }

    pub fn open_keychain(path: &str, password: &str) -> Result<KeychainFile, i32> {
        let c_path = std::ffi::CString::new(path).map_err(|_| -1)?;
        let mut handle: CfType = std::ptr::null();
        let status = unsafe { SecKeychainOpen(c_path.as_ptr(), &mut handle) };
        if status != ERR_SEC_SUCCESS {
            return Err(status);
        }
        let unlock = unsafe {
            SecKeychainUnlock(handle, password.len() as u32, password.as_ptr() as *const c_void, 1)
        };
        if unlock != ERR_SEC_SUCCESS {
            return Err(unlock);
        }
        Ok(KeychainFile { handle, path: path.to_string() })
    }

    pub fn delete_keychain(kc: &KeychainFile) -> Result<(), i32> {
        let status = unsafe { SecKeychainDelete(kc.handle) };
        if status == ERR_SEC_SUCCESS || status == ERR_SEC_ITEM_NOT_FOUND {
            Ok(())
        } else {
            Err(status)
        }
    }

    const ERR_SEC_SUCCESS: i32 = 0;
    const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    fn make_dict(pairs: &[(CfType, CfType)]) -> CfDict {
        let keys: Vec<CfType> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<CfType> = pairs.iter().map(|p| p.1).collect();
        unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                pairs.len() as isize,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        }
    }

    fn base_query(service: &str, account: &str) -> (CfDict, Vec<CfType>) {
        let svc = pulse_telemetry::cfstr(service);
        let acct = pulse_telemetry::cfstr(account);
        let dict = unsafe {
            make_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, svc),
                (kSecAttrAccount, acct),
            ])
        };
        (dict, vec![svc, acct])
    }

    // Query-type SecItem calls (CopyMatching / Delete) search the
    // process keychain search list; there is no per-query keychain
    // key (kSecUseKeychain directs SecItemAdd only — measured on the
    // Studio: an add with kSecUseKeychain landed in the target file
    // and the CLI could see it, while CopyMatching scoped with
    // kSecUseKeychain missed it, and the SDK exports no
    // kSecUseSearchList symbol). To query a non-default keychain,
    // scope the process search list with these helpers and restore it
    // afterwards. The shipped app never needs this — it uses the
    // default keychain in a GUI session.

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainCopySearchList(list: *mut CfType) -> i32;
        fn SecKeychainSetSearchList(list: CfType) -> i32;
    }

    extern "C" {
        fn CFArrayGetCount(arr: CfType) -> isize;
        fn CFArrayGetValueAtIndex(arr: CfType, idx: isize) -> CfType;
    }

    /// Snapshot the current process keychain search list (CFArray of
    /// keychain refs) so it can be restored after scoping.
    pub fn current_search_list() -> Option<CfType> {
        let mut list: CfType = std::ptr::null();
        let status = unsafe { SecKeychainCopySearchList(&mut list) };
        if status == ERR_SEC_SUCCESS && !list.is_null() {
            Some(list)
        } else {
            None
        }
    }

    /// Replace the process keychain search list with the given
    /// keychain refs.
    pub fn set_search_list(handles: &[CfType]) -> Result<(), i32> {
        unsafe {
            let list = CFArrayCreate(
                std::ptr::null(),
                handles.as_ptr(),
                handles.len() as isize,
                &kCFTypeArrayCallBacks,
            );
            if list.is_null() {
                return Err(-1);
            }
            let status = SecKeychainSetSearchList(list);
            pulse_telemetry::cf_release(list);
            if status == ERR_SEC_SUCCESS {
                Ok(())
            } else {
                Err(status)
            }
        }
    }

    /// Restore a search list previously taken with current_search_list.
    pub fn restore_search_list(list: CfType) -> Result<(), i32> {
        let status = unsafe { SecKeychainSetSearchList(list) };
        if status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(status)
        }
    }

    /// Element count of a search-list array (diagnostics).
    pub fn search_list_len(list: CfType) -> isize {
        unsafe { CFArrayGetCount(list) }
    }

    #[allow(dead_code)]
    fn _arr_get(list: CfType, idx: isize) -> CfType {
        unsafe { CFArrayGetValueAtIndex(list, idx) }
    }

    fn release_all(dict: CfDict, owned: Vec<CfType>) {
        pulse_telemetry::cf_release(dict);
        for o in owned {
            pulse_telemetry::cf_release(o);
        }
    }

    /// Store (add-or-update, like the Swift KeychainSerialStore.save).
    pub fn store(service: &str, account: &str, data: &[u8]) -> Result<(), i32> {
        store_in(service, account, data, None)
    }

    pub fn store_in(
        service: &str,
        account: &str,
        data: &[u8],
        kc: Option<CfType>,
    ) -> Result<(), i32> {
        unsafe {
            let value_data = CFDataCreate(std::ptr::null(), data.as_ptr(), data.len() as isize);
            let svc = pulse_telemetry::cfstr(service);
            let acct = pulse_telemetry::cfstr(account);
            let mut pairs: Vec<(CfType, CfType)> = vec![
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, svc),
                (kSecAttrAccount, acct),
                (kSecValueData, value_data),
                (kSecAttrAccessible, kSecAttrAccessibleWhenUnlockedThisDeviceOnly),
            ];
            if let Some(handle) = kc {
                pairs.push((kSecUseKeychain, handle));
            }
            let attrs = make_dict(&pairs);
            let status = SecItemAdd(attrs, std::ptr::null_mut());
            pulse_telemetry::cf_release(attrs);
            pulse_telemetry::cf_release(value_data);
            pulse_telemetry::cf_release(svc);
            pulse_telemetry::cf_release(acct);
            if status == ERR_SEC_SUCCESS {
                return Ok(());
            }
            if status != ERR_SEC_DUPLICATE_ITEM {
                return Err(status);
            }
            // Update path: base query + new value
            let value_data2 = CFDataCreate(std::ptr::null(), data.as_ptr(), data.len() as isize);
            let (query, owned) = base_query(service, account);
            let update = make_dict(&[(kSecValueData, value_data2)]);
            let status2 = SecItemUpdate(query, update);
            pulse_telemetry::cf_release(update);
            pulse_telemetry::cf_release(value_data2);
            release_all(query, owned);
            if status2 == ERR_SEC_SUCCESS {
                Ok(())
            } else {
                Err(status2)
            }
        }
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecItemUpdate(query: CfDict, attrs: CfDict) -> i32;
    }

    pub fn load(service: &str, account: &str) -> Option<Vec<u8>> {
        unsafe {
            let svc = pulse_telemetry::cfstr(service);
            let acct = pulse_telemetry::cfstr(account);
            let query = make_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, svc),
                (kSecAttrAccount, acct),
                (kSecReturnData, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
            ]);
            let mut result: CfType = std::ptr::null();
            let status = SecItemCopyMatching(query, &mut result);
            pulse_telemetry::cf_release(query);
            pulse_telemetry::cf_release(svc);
            pulse_telemetry::cf_release(acct);
            if status != ERR_SEC_SUCCESS || result.is_null() {
                return None;
            }
            let len = CFDataGetLength(result);
            let ptr = CFDataGetBytePtr(result);
            let out = if len > 0 && !ptr.is_null() {
                std::slice::from_raw_parts(ptr, len as usize).to_vec()
            } else {
                Vec::new()
            };
            pulse_telemetry::cf_release(result);
            Some(out)
        }
    }

    pub fn delete(service: &str, account: &str) -> Result<(), i32> {
        let (query, owned) = base_query(service, account);
        let status = unsafe { SecItemDelete(query) };
        release_all(query, owned);
        if status == ERR_SEC_SUCCESS || status == ERR_SEC_ITEM_NOT_FOUND {
            Ok(())
        } else {
            Err(status)
        }
    }
}
