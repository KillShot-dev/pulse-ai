//! Native macOS system profile, live network throughput, load averages,
//! and mounted storage volume metrics — zero shell invocations, zero
//! external dependencies beyond libc.

#[cfg(target_os = "macos")]
use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_void, CStr, CString};
use std::time::Instant;
#[cfg(target_os = "macos")]
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Hardware & OS profile
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct SystemProfile {
    pub computer_name: String,
    pub chip: String,
    pub arch: String,
    pub os_version: String,
    pub os_build: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub perf_cores: Option<u32>,
    pub eff_cores: Option<u32>,
    pub mem_total_bytes: u64,
    pub uptime_seconds: u64,
    pub load_avg: [f64; 3],
    pub app_version: String,
}

#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    let mut size: usize = 0;
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..nul]).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

#[cfg(target_os = "macos")]
fn sysctl_u32(name: &str) -> Option<u32> {
    let cname = CString::new(name).ok()?;
    let mut val: u32 = 0;
    let mut size = std::mem::size_of::<u32>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u32 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 { Some(val) } else { None }
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let cname = CString::new(name).ok()?;
    let mut val: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u64 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 { Some(val) } else { None }
}

#[cfg(target_os = "macos")]
pub fn read_uptime_seconds() -> u64 {
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut tv as *mut libc::timeval as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || tv.tv_sec <= 0 {
        return 0;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(tv.tv_sec as u64)
}

#[cfg(target_os = "macos")]
pub fn read_load_avg() -> [f64; 3] {
    let mut avg = [0.0f64; 3];
    let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    if n == 3 {
        [
            (avg[0] * 100.0).round() / 100.0,
            (avg[1] * 100.0).round() / 100.0,
            (avg[2] * 100.0).round() / 100.0,
        ]
    } else {
        [0.0, 0.0, 0.0]
    }
}

#[cfg(target_os = "macos")]
pub fn read_system_profile() -> SystemProfile {
    let chip = sysctl_string("machdep.cpu.brand_string")
        .or_else(|| sysctl_string("hw.model"))
        .unwrap_or_else(|| "Apple Silicon".to_string());
    let arch = std::env::consts::ARCH.to_string();
    let os_version = sysctl_string("kern.osproductversion").unwrap_or_else(|| "macOS".to_string());
    let os_build = sysctl_string("kern.osversion").unwrap_or_default();
    let physical_cores = sysctl_u32("hw.physicalcpu").unwrap_or(1);
    let logical_cores = sysctl_u32("hw.logicalcpu").unwrap_or(physical_cores);
    let perf_cores = sysctl_u32("hw.perflevel0.physicalcpu");
    let eff_cores = sysctl_u32("hw.perflevel1.physicalcpu");
    let mem_total_bytes = sysctl_u64("hw.memsize").unwrap_or(0);

    SystemProfile {
        computer_name: crate::shim::computer_name(),
        chip,
        arch,
        os_version,
        os_build,
        physical_cores,
        logical_cores,
        perf_cores,
        eff_cores,
        mem_total_bytes,
        uptime_seconds: read_uptime_seconds(),
        load_avg: read_load_avg(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

// ---------------------------------------------------------------------------
// Live network throughput via getifaddrs (AF_LINK if_data)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetworkSample {
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
    pub active_iface: Option<String>,
}

pub struct NetworkSampler {
    prev_rx: u64,
    prev_tx: u64,
    prev_at: Option<Instant>,
}

impl Default for NetworkSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkSampler {
    pub fn new() -> Self {
        let mut s = NetworkSampler {
            prev_rx: 0,
            prev_tx: 0,
            prev_at: None,
        };
        let _ = s.sample();
        s
    }

    pub fn sample(&mut self) -> NetworkSample {
        let (rx, tx, iface) = read_net_totals();
        let now = Instant::now();
        let (rx_bps, tx_bps) = compute_rate(self.prev_rx, self.prev_tx, rx, tx, self.prev_at, now);
        self.prev_rx = rx;
        self.prev_tx = tx;
        self.prev_at = Some(now);
        NetworkSample {
            rx_bytes_per_sec: rx_bps,
            tx_bytes_per_sec: tx_bps,
            total_rx_bytes: rx,
            total_tx_bytes: tx,
            active_iface: iface,
        }
    }
}

pub fn compute_rate(
    prev_rx: u64,
    prev_tx: u64,
    cur_rx: u64,
    cur_tx: u64,
    prev_at: Option<Instant>,
    now: Instant,
) -> (f64, f64) {
    let Some(t0) = prev_at else {
        return (0.0, 0.0);
    };
    let dt = now.duration_since(t0).as_secs_f64();
    if dt <= 0.001 {
        return (0.0, 0.0);
    }
    let drx = cur_rx.saturating_sub(prev_rx) as f64 / dt;
    let dtx = cur_tx.saturating_sub(prev_tx) as f64 / dt;
    ((drx * 10.0).round() / 10.0, (dtx * 10.0).round() / 10.0)
}

#[cfg(target_os = "macos")]
fn read_net_totals() -> (u64, u64, Option<String>) {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return (0, 0, None);
    }
    let mut total_rx: u64 = 0;
    let mut total_tx: u64 = 0;
    let mut best_iface: Option<(String, u64)> = None;
    let mut cur = ifap;
    while !cur.is_null() {
        unsafe {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0;
            let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
            if is_up
                && !is_loopback
                && !ifa.ifa_addr.is_null()
                && (*ifa.ifa_addr).sa_family as i32 == libc::AF_LINK
                && !ifa.ifa_data.is_null()
            {
                let name = if !ifa.ifa_name.is_null() {
                    CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned()
                } else {
                    String::new()
                };
                // Skip virtual bridge/utun/awdl/llw noise for cleaner physical throughput
                let is_physical = name.starts_with("en") || name.starts_with("bridge");
                if is_physical {
                    let data = &*(ifa.ifa_data as *const libc::if_data);
                    let ib = data.ifi_ibytes as u64;
                    let ob = data.ifi_obytes as u64;
                    total_rx = total_rx.saturating_add(ib);
                    total_tx = total_tx.saturating_add(ob);
                    let combined = ib.saturating_add(ob);
                    if best_iface.as_ref().map_or(true, |(_, b)| combined > *b) && combined > 0 {
                        best_iface = Some((name, combined));
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    unsafe { libc::freeifaddrs(ifap) };
    (total_rx, total_tx, best_iface.map(|(n, _)| n))
}

// ---------------------------------------------------------------------------
// Mounted storage volumes via getfsstat
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct MountedVolume {
    pub name: String,
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub used_pct: f64,
    pub is_internal: bool,
}

#[cfg(target_os = "macos")]
fn cbuf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[allow(dead_code)]
pub fn should_include_volume(mount: &str, fs_type: &str, total_bytes: u64) -> bool {
    if total_bytes == 0 {
        return false;
    }
    if matches!(fs_type, "devfs" | "autofs" | "nullfs" | "fdesc" | "volfs") {
        return false;
    }
    if mount == "/" {
        return true;
    }
    if mount.starts_with("/Volumes/") {
        return true;
    }
    false
}

#[cfg(target_os = "macos")]
pub fn read_volumes() -> Vec<MountedVolume> {
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    let mut stats: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; count as usize + 8];
    let bufsize = (stats.len() * std::mem::size_of::<libc::statfs>()) as i32;
    let filled = unsafe { libc::getfsstat(stats.as_mut_ptr(), bufsize, libc::MNT_NOWAIT) };
    if filled <= 0 {
        return Vec::new();
    }
    let mut seen_mounts = HashSet::new();
    let mut out = Vec::new();
    for st in stats.iter().take(filled as usize) {
        let mount = cbuf_to_string(&st.f_mntonname);
        let device = cbuf_to_string(&st.f_mntfromname);
        let fs_type = cbuf_to_string(&st.f_fstypename);
        let bsize = st.f_bsize as u64;
        let total = st.f_blocks.saturating_mul(bsize);
        let avail = st.f_bavail.saturating_mul(bsize);
        if !should_include_volume(&mount, &fs_type, total) || !seen_mounts.insert(mount.clone()) {
            continue;
        }
        let used = total.saturating_sub(avail);
        let used_pct = if total > 0 {
            ((used as f64 / total as f64) * 1000.0).round() / 10.0
        } else {
            0.0
        };
        let name = if mount == "/" {
            "Macintosh HD".to_string()
        } else {
            mount
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&mount)
                .to_string()
        };
        out.push(MountedVolume {
            name,
            mount_point: mount.clone(),
            device,
            fs_type,
            total_bytes: total,
            used_bytes: used,
            free_bytes: avail,
            used_pct,
            is_internal: mount == "/",
        });
    }
    out.sort_by(|a, b| b.is_internal.cmp(&a.is_internal).then_with(|| a.name.cmp(&b.name)));
    out
}

#[cfg(target_os = "windows")]
mod win_impl {
    use super::*;
    use std::ffi::c_void;

    const HKEY_LOCAL_MACHINE: isize = 0x80000002u32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x00000002;
    const ALL_PROCESSOR_GROUPS: u16 = 0xFFFF;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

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
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount64() -> u64;
        fn GetActiveProcessorCount(group: u16) -> u32;
        fn GetLogicalDriveStringsW(len: u32, buf: *mut u16) -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(
            dir: *const u16,
            free_bytes_available: *mut u64,
            total_bytes: *mut u64,
            total_free_bytes: *mut u64,
        ) -> i32;
        fn GetVolumeInformationW(
            root: *const u16,
            vol_name: *mut u16,
            vol_name_size: u32,
            serial: *mut u32,
            max_comp: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_size: u32,
        ) -> i32;
    }

    // MIB_IF_ROW2 layout (Windows Vista+, 64-bit):
    // InterfaceLuid (8) + InterfaceIndex (4) + InterfaceGuid (16) + Alias (514)
    // + Description (514) + PhysicalAddressLength (4) + PhysicalAddress (32)
    // + PermanentPhysicalAddress (32) + Mtu (4) + Type (4) + TunnelType (4)
    // + MediaType (4) + PhysicalMediumType (4) + AccessType (4) + DirectionType (4)
    // + InterfaceAndOperStatusFlags (1) + pad(3) + OperStatus (4) + AdminStatus (4)
    // + MediaConnectState (4) + NetworkGuid (16) + ConnectionType (4) + pad(4)
    // + TransmitLinkSpeed (8) + ReceiveLinkSpeed (8) + InOctets (8) ... OutOctets (8)
    #[repr(C)]
    struct MibIfRow2 {
        interface_luid: u64,
        interface_index: u32,
        interface_guid: [u8; 16],
        alias: [u16; 257],
        description: [u16; 257],
        physical_address_length: u32,
        physical_address: [u8; 32],
        permanent_physical_address: [u8; 32],
        mtu: u32,
        if_type: u32,
        tunnel_type: u32,
        media_type: u32,
        physical_medium_type: u32,
        access_type: u32,
        direction_type: u32,
        flags: u8,
        oper_status: u32,
        admin_status: u32,
        media_connect_state: u32,
        network_guid: [u8; 16],
        connection_type: u32,
        transmit_link_speed: u64,
        receive_link_speed: u64,
        in_octets: u64,
        in_ucast_pkts: u64,
        in_nucast_pkts: u64,
        in_discards: u64,
        in_errors: u64,
        in_unknown_protos: u64,
        in_ucast_octets: u64,
        in_multicast_octets: u64,
        in_broadcast_octets: u64,
        out_octets: u64,
        out_ucast_pkts: u64,
        out_nucast_pkts: u64,
        out_discards: u64,
        out_errors: u64,
        out_ucast_octets: u64,
        out_multicast_octets: u64,
        out_broadcast_octets: u64,
        out_qlen: u64,
    }

    #[repr(C)]
    struct MibIfTable2 {
        num_entries: u32,
        table: [MibIfRow2; 1],
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIfTable2(table: *mut *mut MibIfTable2) -> u32;
        fn FreeMibTable(memory: *mut c_void);
    }

    fn reg_sz(subkey: &str, value: &str) -> Option<String> {
        let sk: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let val: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let mut size: u32 = 512;
        let mut buf = vec![0u16; 256];
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                sk.as_ptr(),
                val.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut c_void,
                &mut size,
            )
        };
        if rc != 0 {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn read_uptime_seconds() -> u64 {
        unsafe { GetTickCount64() / 1000 }
    }

    pub fn read_load_avg() -> [f64; 3] {
        [0.0, 0.0, 0.0]
    }

    pub fn read_system_profile() -> SystemProfile {
        let chip = reg_sz(
            "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",
            "ProcessorNameString",
        )
        .unwrap_or_else(|| "Windows Processor".to_string());
        let build = reg_sz(
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
            "CurrentBuildNumber",
        )
        .unwrap_or_default();
        let display_ver = reg_sz(
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
            "DisplayVersion",
        )
        .unwrap_or_default();
        let build_num: u32 = build.parse().unwrap_or(0);
        let os_major = if build_num >= 22000 { "Windows 11" } else { "Windows 10" };
        let os_version = if display_ver.is_empty() {
            os_major.to_string()
        } else {
            format!("{os_major} {display_ver}")
        };
        let logical = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1);
        let mem_total_bytes = pulse_telemetry::mem_info().map(|(_, t)| t).unwrap_or(0);
        SystemProfile {
            computer_name: crate::shim::computer_name(),
            chip,
            arch: std::env::consts::ARCH.to_string(),
            os_version,
            os_build: build,
            physical_cores: logical,
            logical_cores: logical,
            perf_cores: None,
            eff_cores: None,
            mem_total_bytes,
            uptime_seconds: read_uptime_seconds(),
            load_avg: [0.0, 0.0, 0.0],
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    pub fn read_net_totals() -> (u64, u64, Option<String>) {
        let mut table: *mut MibIfTable2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
            return (0, 0, None);
        }
        let mut total_rx: u64 = 0;
        let mut total_tx: u64 = 0;
        let mut best: Option<(String, u64)> = None;
        unsafe {
            let count = (*table).num_entries as usize;
            let rows = std::slice::from_raw_parts((*table).table.as_ptr(), count);
            for row in rows {
                // IF_TYPE_ETHERNET_CSMACD (6) or IF_TYPE_IEEE80211 (71), OperStatusUp (1)
                if row.oper_status == 1 && (row.if_type == 6 || row.if_type == 71) {
                    total_rx = total_rx.saturating_add(row.in_octets);
                    total_tx = total_tx.saturating_add(row.out_octets);
                    let sum = row.in_octets.saturating_add(row.out_octets);
                    if sum > 0 && best.as_ref().map_or(true, |(_, b)| sum > *b) {
                        let nul = row.alias.iter().position(|&c| c == 0).unwrap_or(row.alias.len());
                        let name = String::from_utf16_lossy(&row.alias[..nul]);
                        best = Some((name, sum));
                    }
                }
            }
            FreeMibTable(table as *mut c_void);
        }
        (total_rx, total_tx, best.map(|(n, _)| n))
    }

    pub fn read_volumes() -> Vec<MountedVolume> {
        let mut buf = [0u16; 512];
        let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
        if len == 0 || len > buf.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for slice in buf[..len].split(|&c| c == 0) {
            if slice.is_empty() {
                continue;
            }
            let mut root: Vec<u16> = slice.to_vec();
            root.push(0);
            let dtype = unsafe { GetDriveTypeW(root.as_ptr()) };
            if dtype != DRIVE_FIXED && dtype != DRIVE_REMOVABLE {
                continue;
            }
            let mut avail: u64 = 0;
            let mut total: u64 = 0;
            let mut total_free: u64 = 0;
            if unsafe {
                GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut total_free)
            } == 0
                || total == 0
            {
                continue;
            }
            let mut label_buf = [0u16; 128];
            let mut fs_buf = [0u16; 64];
            let _ = unsafe {
                GetVolumeInformationW(
                    root.as_ptr(),
                    label_buf.as_mut_ptr(),
                    label_buf.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs_buf.as_mut_ptr(),
                    fs_buf.len() as u32,
                )
            };
            let mount = String::from_utf16_lossy(slice);
            let lnul = label_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let label = String::from_utf16_lossy(&label_buf[..lnul]);
            let fnul = fs_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let fs_type = String::from_utf16_lossy(&fs_buf[..fnul]);
            let used = total.saturating_sub(avail);
            let used_pct = ((used as f64 / total as f64) * 1000.0).round() / 10.0;
            let drive_letter = mount.trim_end_matches('\\');
            let name = if label.is_empty() {
                format!("Local Disk ({drive_letter})")
            } else {
                format!("{label} ({drive_letter})")
            };
            out.push(MountedVolume {
                name,
                mount_point: mount.clone(),
                device: drive_letter.to_string(),
                fs_type: if fs_type.is_empty() { "NTFS".into() } else { fs_type },
                total_bytes: total,
                used_bytes: used,
                free_bytes: avail,
                used_pct,
                is_internal: dtype == DRIVE_FIXED && drive_letter.eq_ignore_ascii_case("C:"),
            });
        }
        out.sort_by(|a, b| b.is_internal.cmp(&a.is_internal).then_with(|| a.mount_point.cmp(&b.mount_point)));
        out
    }
}

#[cfg(target_os = "windows")]
pub use win_impl::{read_load_avg, read_net_totals, read_system_profile, read_uptime_seconds, read_volumes};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn compute_rate_handles_first_sample_and_deltas() {
        let now = Instant::now();
        assert_eq!(compute_rate(0, 0, 1000, 500, None, now), (0.0, 0.0));
        let earlier = now - Duration::from_secs(2);
        let (rx, tx) = compute_rate(1000, 500, 3000, 1500, Some(earlier), now);
        assert!((rx - 1000.0).abs() < 1.0);
        assert!((tx - 500.0).abs() < 1.0);
    }

    #[test]
    fn compute_rate_saturates_on_counter_reset() {
        let now = Instant::now();
        let earlier = now - Duration::from_secs(1);
        assert_eq!(compute_rate(5000, 5000, 100, 100, Some(earlier), now), (0.0, 0.0));
    }

    #[test]
    fn volume_filter_keeps_root_and_mounted_volumes() {
        assert!(should_include_volume("/", "apfs", 1_000_000));
        assert!(should_include_volume("/Volumes/T7 Shield", "apfs", 2_000_000));
        assert!(!should_include_volume("/dev", "devfs", 1000));
        assert!(!should_include_volume("/System/Volumes/VM", "apfs", 1_000_000));
        assert!(!should_include_volume("/Volumes/Empty", "apfs", 0));
    }
}
