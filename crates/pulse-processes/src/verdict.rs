//! Full Process Verdict — a faithful port of the Swift build's
//! SigningService.swift (Services/SigningService.swift): signing
//! identifier + Team ID, certificate authority chain (leaf → root
//! subject summaries), designated requirement text, hardened-runtime
//! flag, Gatekeeper architecture validity, the notarization
//! heuristic (Developer ID + notarization OID in the DR + GK pass,
//! labelled a heuristic exactly as Swift labels it), the safe-to-quit
//! score with its stated reasons, and the plain-English summary.
//! No fake certainty: values are what the Security framework returns;
//! a missing signature yields the same early-return verdict Swift
//! produces.

use pulse_telemetry::{cf_release, cf_to_string, cfstr, CfDict, CfType};
use std::ffi::c_void;

const K_SEC_CS_SIGNING_INFORMATION: u32 = 2;
const ERR_SEC_SUCCESS: i32 = 0;
// SecStaticCode.h: kSecCSCheckNestedCode = 1<<3;
// kSecCSCheckGatekeeperArchitectures = (1<<6) | kSecCSCheckAllArchitectures(1).
const K_SEC_CS_CHECK_NESTED_CODE: u32 = 1 << 3;
const K_SEC_CS_CHECK_GATEKEEPER_ARCHITECTURES: u32 = (1 << 6) | 1;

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
    fn CFNumberGetValue(number: CfType, ty: isize, value: *mut c_void) -> u8;
    fn CFArrayGetCount(array: CfType) -> isize;
    fn CFArrayGetValueAtIndex(array: CfType, idx: isize) -> CfType;
    fn CFGetTypeID(value: CfType) -> usize;
    fn CFURLCreateWithFileSystemPath(
        allocator: CfType,
        path: CfType,
        path_style: isize,
        is_directory: u8,
    ) -> CfType;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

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
    fn SecStaticCodeCheckValidityWithErrors(
        code: CfType,
        flags: u32,
        requirement: CfType,
        error: *mut CfType,
    ) -> i32;
    fn SecCertificateCopySubjectSummary(cert: CfType) -> CfType;
    fn SecRequirementCopyString(requirement: CfType, flags: u32, text: *mut CfType) -> i32;
    fn SecRequirementGetTypeID() -> usize;
    static kSecGuestAttributePid: CfType;
    static kSecCodeInfoIdentifier: CfType;
    static kSecCodeInfoTeamIdentifier: CfType;
    static kSecCodeInfoCertificates: CfType;
    static kSecCodeInfoDesignatedRequirement: CfType;
    static kSecCodeInfoFlags: CfType;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Notarization {
    Notarized,
    NotNotarized,
    AdHocOrUnsigned,
    AppleSystem,
    Unknown,
}

impl Notarization {
    /// The rawValue strings of Swift's NotarizationStatus.
    pub fn label(&self) -> &'static str {
        match self {
            Notarization::Notarized => "Notarized (heuristic)",
            Notarization::NotNotarized => "Not notarized",
            Notarization::AdHocOrUnsigned => "Ad hoc / unsigned",
            Notarization::AppleSystem => "Apple system code",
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
    /// None = no clear signal (Swift's nil).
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
            notarization: Notarization::Unknown,
            safe_to_quit: None,
            safe_to_quit_reasons: Vec::new(),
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

unsafe fn dict_string(dict: CfDict, key: CfType) -> Option<String> {
    let v = CFDictionaryGetValue(dict, key);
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

unsafe fn static_code_for_pid(pid: i32) -> Option<CfType> {
    let pid_value = pid.to_ne_bytes();
    let number = CFNumberCreate(
        std::ptr::null(),
        9, // kCFNumberIntType
        pid_value.as_ptr() as *const c_void,
    );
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
    if guest_status != ERR_SEC_SUCCESS || code.is_null() {
        return None;
    }
    let mut static_code: CfType = std::ptr::null();
    let sc_status = SecCodeCopyStaticCode(code, 0, &mut static_code);
    cf_release(code);
    if sc_status != ERR_SEC_SUCCESS || static_code.is_null() {
        return None;
    }
    Some(static_code)
}

unsafe fn static_code_for_path(path: &str) -> Option<CfType> {
    let cf_path = cfstr(path);
    let url = CFURLCreateWithFileSystemPath(std::ptr::null(), cf_path, 0, 0);
    cf_release(cf_path);
    if url.is_null() {
        return None;
    }
    let mut static_code: CfType = std::ptr::null();
    let st = SecStaticCodeCreateWithPath(url, 0, &mut static_code);
    cf_release(url);
    if st != ERR_SEC_SUCCESS || static_code.is_null() {
        return None;
    }
    Some(static_code)
}

fn verdict_for_static_code(static_code: CfType) -> Verdict {
    unsafe {
        let mut info_ref: CfDict = std::ptr::null();
        let status =
            SecCodeCopySigningInformation(static_code, K_SEC_CS_SIGNING_INFORMATION, &mut info_ref);
        if status != ERR_SEC_SUCCESS || info_ref.is_null() {
            // Swift: summary "Unsigned or unreadable signature.",
            // notarization .adHocOrUnsigned, safeToQuit nil with the
            // single reason "No signature to evaluate."
            let mut v = Verdict::unsigned("Unsigned or unreadable signature.");
            v.notarization = Notarization::AdHocOrUnsigned;
            v.safe_to_quit_reasons = vec!["No signature to evaluate.".to_string()];
            return v;
        }
        let mut v = Verdict::unsigned("");
        v.is_signed = true;
        v.identifier = dict_string(info_ref, kSecCodeInfoIdentifier);
        v.team_id = dict_string(info_ref, kSecCodeInfoTeamIdentifier);

        // Certificate chain, leaf -> root subject summaries.
        let certs = CFDictionaryGetValue(info_ref, kSecCodeInfoCertificates);
        if !certs.is_null() {
            let n = CFArrayGetCount(certs);
            for i in 0..n {
                let cert = CFArrayGetValueAtIndex(certs, i);
                if cert.is_null() {
                    continue;
                }
                let summary = SecCertificateCopySubjectSummary(cert);
                if !summary.is_null() {
                    let s = cf_to_string(summary);
                    if !s.is_empty() {
                        v.authority_chain.push(s);
                    }
                    cf_release(summary);
                }
            }
        }

        // Designated requirement — type-checked before use, exactly
        // as Swift does (the value comes from an arbitrary signature).
        let req_obj = CFDictionaryGetValue(info_ref, kSecCodeInfoDesignatedRequirement);
        if !req_obj.is_null() && CFGetTypeID(req_obj) == SecRequirementGetTypeID() {
            let mut text: CfType = std::ptr::null();
            if SecRequirementCopyString(req_obj, 0, &mut text) == ERR_SEC_SUCCESS && !text.is_null()
            {
                let s = cf_to_string(text);
                if !s.is_empty() {
                    v.designated_requirement = Some(s);
                }
                cf_release(text);
            }
        }

        // Code-signing flags: cs_runtime = 0x10000.
        let flags_val = CFDictionaryGetValue(info_ref, kSecCodeInfoFlags);
        if !flags_val.is_null() {
            let mut raw: i64 = 0;
            if CFNumberGetValue(
                flags_val,
                4, // kCFNumberSInt64Type
                &mut raw as *mut i64 as *mut c_void,
            ) != 0
            {
                v.is_hardened_runtime = (raw as u64 & 0x10000) != 0;
            }
        }
        cf_release(info_ref);

        v.is_apple_system = v.team_id.is_none()
            && v
                .authority_chain
                .last()
                .map_or(false, |root| root.contains("Apple Root CA"))
            && v.designated_requirement
                .as_deref()
                .map_or(false, |dr| dr.contains("anchor apple"));

        // Gatekeeper architecture validity (public, user-space).
        let mut error: CfType = std::ptr::null();
        let gatekeeper_ok = SecStaticCodeCheckValidityWithErrors(
            static_code,
            K_SEC_CS_CHECK_GATEKEEPER_ARCHITECTURES | K_SEC_CS_CHECK_NESTED_CODE,
            std::ptr::null(),
            &mut error,
        ) == ERR_SEC_SUCCESS;
        if !error.is_null() {
            cf_release(error);
        }

        v.notarization = notarization_status(&v, gatekeeper_ok);
        apply_safe_to_quit(&mut v);
        v.summary = plain_english_summary(&v);
        v
    }
}

fn notarization_status(v: &Verdict, gatekeeper_ok: bool) -> Notarization {
    if v.is_apple_system {
        return Notarization::AppleSystem;
    }
    let dr = match &v.designated_requirement {
        None => return Notarization::Unknown,
        Some(d) => d.as_str(),
    };
    let has_oid = dr.contains("1.2.840.113635.100.6.2.6");
    let developer_id = dr.contains("anchor apple generic");
    if developer_id && has_oid && gatekeeper_ok {
        return Notarization::Notarized;
    }
    if developer_id {
        return Notarization::NotNotarized;
    }
    if dr.contains("adhoc") {
        return Notarization::AdHocOrUnsigned;
    }
    Notarization::Unknown
}

/// The safe-to-quit heuristic, ported line for line: inputs stated,
/// conservative thresholds (only >= +1 says likely safe, only
/// <= -2 says do not; between is honestly "no clear signal"), and a
/// structural guarantee the reasons list is never empty.
fn apply_safe_to_quit(v: &mut Verdict) {
    let mut reasons: Vec<String> = Vec::new();
    let mut score: i32 = 0;

    if v.is_apple_system {
        reasons.push("Signed by Apple as system code — quitting may destabilise macOS.".into());
        score -= 3;
    }
    if v.team_id.is_none() && !v.is_apple_system {
        reasons.push("No Team ID — not distributed through a registered developer account.".into());
        score -= 1;
    }
    match v.notarization {
        Notarization::Notarized => {
            reasons.push(
                "Developer ID signed and notarized — a known, accountable publisher.".into(),
            );
            score += 1;
        }
        Notarization::NotNotarized => {
            reasons.push("Developer ID signed, but not notarized — Apple has not scanned this binary and no notarization ticket is attached to it.".into());
        }
        Notarization::Unknown => {
            reasons.push("Notarization could not be determined from the signature, so it can't count for or against quitting.".into());
        }
        Notarization::AdHocOrUnsigned => {
            reasons.push("Ad hoc or unsigned — no publisher identity to vouch for it.".into());
            score -= 1;
        }
        Notarization::AppleSystem => {}
    }
    if let Some(id) = &v.identifier {
        if id.starts_with("com.apple.") {
            reasons.push(format!("Apple bundle identifier ({id})."));
            score -= 2;
        }
    }
    if reasons.is_empty() {
        reasons.push("Signed, with no strong signal either way in the checks Pulse runs.".into());
    }
    v.safe_to_quit_reasons = reasons;
    v.safe_to_quit = if score >= 1 {
        Some(true)
    } else if score <= -2 {
        Some(false)
    } else {
        None
    };
}

fn plain_english_summary(v: &Verdict) -> String {
    if v.is_apple_system {
        return "Part of macOS itself, signed by Apple.".to_string();
    }
    if let Some(team) = &v.team_id {
        let leaf = v
            .authority_chain
            .first()
            .cloned()
            .unwrap_or_else(|| "an identified developer".to_string());
        return format!(
            "Signed by {} (Team ID {}). {}.",
            leaf,
            team,
            v.notarization.label()
        );
    }
    format!(
        "No registered developer identity. {}.",
        v.notarization.label()
    )
}

/// Verdict for a running process (Swift: verdict(forPID:)).
pub fn verdict_for_pid(pid: i32) -> Verdict {
    unsafe {
        match static_code_for_pid(pid) {
            None => Verdict::unsigned(&format!("Could not obtain a code object for pid {pid}.")),
            Some(sc) => {
                let v = verdict_for_static_code(sc);
                cf_release(sc);
                v
            }
        }
    }
}

/// Verdict for a binary/app on disk (Swift: verdict(forURL:)).
pub fn verdict_for_path(path: &str) -> Verdict {
    unsafe {
        match static_code_for_path(path) {
            None => Verdict::unsigned(&format!(
                "Could not read code signing for {}.",
                path.rsplit('/').next().unwrap_or(path)
            )),
            Some(sc) => {
                let v = verdict_for_static_code(sc);
                cf_release(sc);
                v
            }
        }
    }
}
