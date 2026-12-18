//! Startup inventory — a port of the Swift build's
//! StartupInventory.swift: every LaunchAgent/LaunchDaemon plist in
//! the three standard directories, parsed read-only. Malformed
//! plists are skipped, never fatal. No writes happen here — exactly
//! as in Swift v1, disabling an item stays gated behind the
//! (disabled) helper, and the UI says so.
//!
//! Enabled state mirrors Swift's two-signal rule: the plist's own
//! "Disabled" key is the base signal; for user LaunchAgents the live
//! SMAppService.agent(plistName:) status (via the ObjC shim) wins
//! when it answers — .enabled and .requiresApproval mean enabled,
//! .notRegistered means disabled, .notFound keeps the plist signal
//! (the pre-fix Swift bug was using the login-item API here, which
//! answered .notFound for nearly every agent and reported almost
//! all of them disabled; this port uses the agent API, as fixed).

use std::path::PathBuf;

pub struct StartupItem {
    pub label: String,
    pub executable: Option<String>,
    pub arguments: Vec<String>,
    pub run_at_load: bool,
    pub is_enabled: bool,
    pub source: &'static str, // StartupSource.rawValue
    pub plist_path: String,
}

impl StartupItem {
    pub fn to_json(&self) -> String {
        let args: Vec<String> = self
            .arguments
            .iter()
            .map(|a| format!("\"{}\"", pulse_processes::json_esc(a)))
            .collect();
        format!(
            "{{\"id\":\"{}:{}\",\"label\":\"{}\",\"executable\":{},\"arguments\":[{}],\"run_at_load\":{},\"is_enabled\":{},\"source\":\"{}\",\"plist_path\":\"{}\"}}",
            self.source,
            pulse_processes::json_esc(&self.label),
            pulse_processes::json_esc(&self.label),
            match &self.executable {
                Some(e) => format!("\"{}\"", pulse_processes::json_esc(e)),
                None => "null".to_string(),
            },
            args.join(","),
            self.run_at_load,
            self.is_enabled,
            self.source,
            pulse_processes::json_esc(&self.plist_path),
        )
    }
}

#[cfg(target_os = "macos")]
const SRC_USER: &str = "User LaunchAgent";
#[cfg(target_os = "macos")]
const SRC_SYS_AGENT: &str = "System LaunchAgent";
#[cfg(target_os = "macos")]
const SRC_SYS_DAEMON: &str = "System LaunchDaemon";

#[cfg(target_os = "macos")]
pub fn load_inventory(home: &PathBuf) -> Vec<StartupItem> {
    let mut items = Vec::new();
    items.extend(parse_directory(home.join("Library/LaunchAgents"), SRC_USER, true));
    items.extend(parse_directory(PathBuf::from("/Library/LaunchAgents"), SRC_SYS_AGENT, false));
    items.extend(parse_directory(PathBuf::from("/Library/LaunchDaemons"), SRC_SYS_DAEMON, false));
    // Swift sorts by (source.rawValue, label).
    items.sort_by(|a, b| (a.source, &a.label).cmp(&(b.source, &b.label)));
    items
}

#[cfg(target_os = "macos")]
fn parse_directory(dir: PathBuf, source: &'static str, is_user: bool) -> Vec<StartupItem> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            // .skipsHiddenFiles + pathExtension == "plist"
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.')
                && p.extension().and_then(|x| x.to_str()) == Some("plist")
        })
        .collect();
    paths.sort();
    for path in paths {
        if let Some(item) = parse_plist(&path, source, is_user) {
            out.push(item);
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn parse_plist(path: &PathBuf, source: &'static str, is_user: bool) -> Option<StartupItem> {
    let value = plist::Value::from_file(path).ok()?;
    let dict = value.as_dictionary()?;

    let file_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let label = dict
        .get("Label")
        .and_then(|v| v.as_string())
        .map(|s| s.to_string())
        .unwrap_or(file_stem);

    // launchd semantics: when ProgramArguments is present, its first
    // element IS the executable and the rest are arguments.
    let mut executable: Option<String> = None;
    let mut arguments: Vec<String> = Vec::new();
    let program_args: Vec<String> = dict
        .get("ProgramArguments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_string().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if !program_args.is_empty() {
        executable = Some(program_args[0].clone());
        arguments = program_args[1..].to_vec();
    } else if let Some(p) = dict.get("Program").and_then(|v| v.as_string()) {
        executable = Some(p.to_string());
    }

    let run_at_load = dict
        .get("RunAtLoad")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let plist_disabled = dict
        .get("Disabled")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let mut enabled = !plist_disabled;

    if is_user {
        let plist_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        // SMAppServiceStatus: 0 notRegistered, 1 enabled,
        // 2 requiresApproval, 3 notFound, -1 error.
        match crate::shim::sm_status(&plist_name) {
            1 | 2 => enabled = true,
            0 => enabled = false,
            _ => {} // notFound / error — keep the plist signal
        }
    }

    Some(StartupItem {
        label,
        executable,
        arguments,
        run_at_load,
        is_enabled: enabled,
        source,
        plist_path: path.to_string_lossy().into_owned(),
    })
}

#[cfg(target_os = "windows")]
pub fn load_inventory(_home: &PathBuf) -> Vec<StartupItem> {
    use std::ffi::c_void;

    const HKEY_CURRENT_USER: isize = 0x80000001u32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x80000002u32 as isize;
    const KEY_READ: u32 = 0x20019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            sub_key: *const u16,
            options: u32,
            sam: u32,
            result: *mut isize,
        ) -> i32;
        fn RegEnumValueW(
            hkey: isize,
            index: u32,
            value_name: *mut u16,
            cch_value_name: *mut u32,
            reserved: *mut u32,
            val_type: *mut u32,
            data: *mut u8,
            cb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn read_run_key(root: isize, subkey: &str, source: &'static str) -> Vec<StartupItem> {
        let mut out = Vec::new();
        let wsub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey: isize = 0;
        if unsafe { RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
            return out;
        }
        let mut idx = 0u32;
        loop {
            let mut name_buf = [0u16; 512];
            let mut name_len = name_buf.len() as u32;
            let mut val_type = 0u32;
            let mut data_buf = vec![0u8; 4096];
            let mut data_len = data_buf.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    hkey,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    &mut val_type,
                    data_buf.as_mut_ptr(),
                    &mut data_len,
                )
            };
            if rc != 0 {
                break;
            }
            idx += 1;
            if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
                continue;
            }
            let label = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let u16_slice = unsafe {
                std::slice::from_raw_parts(
                    data_buf.as_ptr() as *const c_void as *const u16,
                    (data_len as usize) / 2,
                )
            };
            let nul = u16_slice.iter().position(|&c| c == 0).unwrap_or(u16_slice.len());
            let cmd = String::from_utf16_lossy(&u16_slice[..nul]).trim().to_string();
            let exe_path = cmd.trim_matches('"').split(".exe").next().map(|s| format!("{s}.exe"));
            out.push(StartupItem {
                label,
                executable: if cmd.is_empty() { None } else { Some(cmd) },
                arguments: Vec::new(),
                run_at_load: true,
                is_enabled: true,
                source,
                plist_path: exe_path.unwrap_or_default(),
            });
        }
        unsafe { RegCloseKey(hkey) };
        out
    }

    let mut items = Vec::new();
    items.extend(read_run_key(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        "User Startup (Registry)",
    ));
    items.extend(read_run_key(
        HKEY_LOCAL_MACHINE,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        "System Startup (Registry)",
    ));
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup");
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                items.push(StartupItem {
                    label: name,
                    executable: Some(path.to_string_lossy().into_owned()),
                    arguments: Vec::new(),
                    run_at_load: true,
                    is_enabled: true,
                    source: "User Startup Folder",
                    plist_path: path.to_string_lossy().into_owned(),
                });
            }
        }
    }
    items.sort_by(|a, b| (a.source, &a.label).cmp(&(b.source, &b.label)));
    items
}

pub fn inventory_json(home: &PathBuf) -> String {
    let items = load_inventory(home);
    let parts: Vec<String> = items.iter().map(|i| i.to_json()).collect();
    format!("[{}]", parts.join(","))
}
