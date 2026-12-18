//! pulse-telemetryd — Phase 1 telemetry daemon for Pulse AI.
//!
//! Modes:
//!   sampler  [--cpu-ch a,b] [--dram-ch a] [--ane-ch a]
//!            Emits JSON sample lines on stdout. Control lines on stdin:
//!            "cadence <hz>" | "pause" | "resume" | "quit".
//!   daemon   [--socket PATH] [--log PATH] [-- sampler-args...]
//!            Supervises a sampler child (respawn with backoff on exit),
//!            streams its JSON lines to Unix-socket clients. A client line
//!            "cmd <control line>" is forwarded to the sampler's stdin.
//!   consume  [--socket PATH] [--cmd "cadence 0.2"] [--secs N]
//!            Minimal socket consumer: prints sample lines.
//!   watch    [--groups "Energy Model,SoC Stats"] [--idle-secs 10]
//!            [--burn-secs 30] [--burn-threads 4] [--out PATH]
//!            R&D: snapshot all simple-format channels in the groups across
//!            idle -> CPU burn -> idle windows and report per-channel rates.
use pulse_telemetry::*;
#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::io::{BufRead, Write};
#[cfg(unix)]
use std::io::{BufReader, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
#[cfg(unix)]
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
fn now_ts() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // HH:MM:SS local-ish (UTC offset not computed; seconds-of-day UTC is fine for logs)
    let sod = secs % 86400;
    format!("{} (epoch {})", format!("{:02}:{:02}:{:02}", sod / 3600, (sod % 3600) / 60, sod % 60), secs)
}

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

// ================= sampler mode =================
#[cfg(target_os = "macos")]
extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

/// QOS_CLASS_UTILITY from <sys/qos.h>.
#[cfg(target_os = "macos")]
const QOS_CLASS_UTILITY: u32 = 17;

/// Neon 038 R49: drop the sampler thread to utility QoS on macOS.
fn set_utility_qos() {
    #[cfg(target_os = "macos")]
    {
        let rc = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) };
        if rc != 0 {
            eprintln!("[sampler] pthread_set_qos_class_self_np(utility) rc={rc}");
        }
    }
}

fn mode_sampler(args: &[String]) {
    set_utility_qos();
    let mut pm = PowerMap::default();
    if let Some(v) = arg_val(args, "--cpu-ch") {
        pm.cpu = split_list(&v);
    }
    if let Some(v) = arg_val(args, "--dram-ch") {
        pm.dram = split_list(&v);
    }
    if let Some(v) = arg_val(args, "--ane-ch") {
        pm.ane = split_list(&v);
    }
    if let Some(v) = arg_val(args, "--gpu-ch") {
        pm.gpu = split_list(&v);
    }

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut sampler = Sampler::new(pm);
    let mut interval = Duration::from_millis(1000);
    let mut paused = false;
    let mut next_due = Instant::now() + interval;
    let stdout = std::io::stdout();
    // Block on the control channel until the next sample is due (or a
    // control line arrives) instead of polling every 20 ms — the old poll
    // loop woke the process 50x/s around the clock.
    loop {
        let wait = if paused {
            Duration::from_secs(3600)
        } else {
            next_due.saturating_duration_since(Instant::now())
        };
        match rx.recv_timeout(wait) {
            Ok(line) => {
                let parts: Vec<&str> = line.trim().split_whitespace().collect();
                match parts.as_slice() {
                    ["cadence", hz] => {
                        if let Ok(hz) = hz.parse::<f64>() {
                            if hz > 0.0 {
                                let ms = (1000.0 / hz).round() as u64;
                                interval = Duration::from_millis(ms.clamp(50, 600_000));
                                next_due = Instant::now() + interval;
                                eprintln!("[sampler] cadence set to {} Hz ({} ms)", hz, interval.as_millis());
                            }
                        }
                    }
                    ["pause"] => {
                        paused = true;
                        eprintln!("[sampler] paused");
                    }
                    ["resume"] => {
                        paused = false;
                        next_due = Instant::now() + interval;
                        eprintln!("[sampler] resumed");
                    }
                    ["quit"] => {
                        eprintln!("[sampler] quit");
                        return;
                    }
                    _ => {
                        eprintln!("[sampler] unknown control line: {:?}", line.trim());
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !paused {
                    let s = sampler.sample();
                    let mut out = stdout.lock();
                    let _ = writeln!(out, "{}", s.to_json());
                    let _ = out.flush();
                    next_due = Instant::now() + interval;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("[sampler] stdin closed, exiting");
                return;
            }
        }
    }
}

// ================= daemon (supervisor) mode =================
#[cfg(unix)]
mod unix_daemon {
    use super::*;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

extern "C" {
    fn getpeereid(socket: i32, euid: *mut u32, egid: *mut u32) -> i32;
    fn geteuid() -> u32;
}

fn peer_is_same_user(stream: &UnixStream) -> bool {
    let mut euid: u32 = u32::MAX;
    let mut egid: u32 = u32::MAX;
    let rc = unsafe { getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    if rc != 0 {
        return false;
    }
    euid == unsafe { geteuid() }
}

struct Sup {
    child: Mutex<Option<Child>>,
    child_stdin: Mutex<Option<std::process::ChildStdin>>,
    clients: Mutex<Vec<UnixStream>>,
    log: Mutex<std::fs::File>,
    log_path: String,
    sampler_args: Vec<String>,
    exe: String,
}

impl Sup {
    fn log(&self, msg: &str) {
        let line = format!("[{}] {}", now_ts(), msg);
        eprintln!("{}", line);
        if let Ok(mut f) = self.log.lock() {
            if let Ok(meta) = f.metadata() {
                if meta.len() >= MAX_LOG_BYTES {
                    let rotated = format!("{}.1", self.log_path);
                    let _ = std::fs::remove_file(&rotated);
                    let _ = std::fs::rename(&self.log_path, &rotated);
                    if let Ok(fresh) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.log_path)
                    {
                        *f = fresh;
                    }
                }
            }
            let _ = writeln!(f, "{}", line);
            let _ = f.flush();
        }
    }
    fn broadcast(&self, line: &str) {
        // echo to daemon stdout for foreground runs
        println!("{}", line);
        let _ = std::io::stdout().flush();
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain_mut(|c| c.write_all(line.as_bytes()).is_ok() && c.write_all(b"\n").is_ok());
        }
    }
}

fn spawn_sampler(sup: &Arc<Sup>) -> bool {
    let mut cmd = Command::new(&sup.exe);
    cmd.arg("sampler").args(&sup.sampler_args);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            let stdin = child.stdin.take();
            let stdout = child.stdout.take().unwrap();
            *sup.child_stdin.lock().unwrap() = stdin;
            *sup.child.lock().unwrap() = Some(child);
            sup.log(&format!("sampler spawned pid={}", pid));
            let sup2 = sup.clone();
            std::thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(l) => sup2.broadcast(&l),
                        Err(_) => break,
                    }
                }
                sup2.log("sampler stdout closed");
            });
            true
        }
        Err(e) => {
            sup.log(&format!("sampler spawn FAILED: {}", e));
            false
        }
    }
}

pub fn mode_daemon(args: &[String]) {
    let socket_path = arg_val(args, "--socket").unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{}/pulse-core/pulse-telemetry.sock", home)
    });
    let log_path = arg_val(args, "--log").unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{}/pulse-core/telemetryd.log", home)
    });
    let sampler_args: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None => Vec::new(),
    };
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "pulse-telemetryd".to_string());
    let log_file = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).expect("open log file");

    let sup = Arc::new(Sup {
        child: Mutex::new(None),
        child_stdin: Mutex::new(None),
        clients: Mutex::new(Vec::new()),
        log: Mutex::new(log_file),
        log_path: log_path.clone(),
        sampler_args,
        exe,
    });

    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind socket");
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    sup.log(&format!("daemon listening on {}", socket_path));

    // accept loop
    let sup_acc = sup.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    if !peer_is_same_user(&s) {
                        sup_acc.log("rejected client with mismatched uid");
                        continue;
                    }
                    let read_half = match s.try_clone() {
                        Ok(h) => h,
                        Err(_) => continue,
                    };
                    sup_acc.clients.lock().unwrap().push(s);
                    sup_acc.log("client connected");
                    let sup_c = sup_acc.clone();
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(read_half);
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match reader.read_line(&mut line) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let t = line.trim();
                                    if let Some(cmd) = t.strip_prefix("cmd ") {
                                        let mut guard = sup_c.child_stdin.lock().unwrap();
                                        if let Some(stdin) = guard.as_mut() {
                                            let _ = writeln!(stdin, "{}", cmd);
                                            let _ = stdin.flush();
                                            sup_c.log(&format!("forwarded control: {}", cmd));
                                        } else {
                                            sup_c.log(&format!("control dropped (no sampler): {}", cmd));
                                        }
                                    }
                                }
                            }
                        }
                        sup_c.log("client disconnected");
                    });
                }
                Err(e) => sup_acc.log(&format!("accept error: {}", e)),
            }
        }
    });

    // supervisor loop
    let mut backoff = Duration::from_millis(500);
    spawn_sampler(&sup);
    let mut spawned_at = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let status = {
            let mut guard = sup.child.lock().unwrap();
            match guard.as_mut() {
                Some(c) => c.try_wait().ok().flatten(),
                None => None,
            }
        };
        if let Some(st) = status {
            sup.log(&format!("sampler exited status={} after {:.1}s; respawning in {:.1}s", st, spawned_at.elapsed().as_secs_f64(), backoff.as_secs_f64()));
            *sup.child.lock().unwrap() = None;
            *sup.child_stdin.lock().unwrap() = None;
            std::thread::sleep(backoff);
            if spawned_at.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_millis(500);
            } else {
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
            spawn_sampler(&sup);
            spawned_at = Instant::now();
        }
    }
}

// ================= consume mode =================
pub fn mode_consume(args: &[String]) {
    let socket_path = arg_val(args, "--socket").unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{}/pulse-core/pulse-telemetry.sock", home)
    });
    let secs: Option<u64> = arg_val(args, "--secs").and_then(|v| v.parse().ok());
    let mut stream = UnixStream::connect(&socket_path).expect("connect to daemon socket");
    if let Some(cmd) = arg_val(args, "--cmd") {
        let _ = writeln!(stream, "cmd {}", cmd);
        let _ = stream.flush();
    }
    stream.set_read_timeout(Some(Duration::from_millis(500))).ok();
    let start = Instant::now();
    let mut reader = BufReader::new(stream);
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if let Some(limit) = secs {
            if start.elapsed() > Duration::from_secs(limit) {
                break;
            }
        }
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    println!("{}", String::from_utf8_lossy(&buf));
                    let _ = std::io::stdout().flush();
                    buf.clear();
                } else {
                    buf.push(byte[0]);
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(_) => break,
        }
    }
}
} // mod unix_daemon

// ================= watch mode (CPU-power R&D, macOS IOReport) =================
#[cfg(target_os = "macos")]
fn snapshot(io: &IoReport, sub: &Sub) -> HashMap<String, ChanVal> {
    let s = sub.sample(io);
    let vals = read_all_simple(io, s);
    cf_release(s);
    let mut map = HashMap::new();
    for v in vals {
        map.insert(v.key(), v);
    }
    map
}

#[cfg(target_os = "macos")]
fn rate_w(cur: &ChanVal, prev: &ChanVal, dt: f64) -> Option<f64> {
    let scale = energy_scale_j(&cur.unit)?;
    if dt <= 0.0 {
        return None;
    }
    Some((cur.value - prev.value) as f64 * scale / dt)
}

#[cfg(target_os = "macos")]
fn mode_watch(args: &[String]) {
    let groups: Vec<String> = arg_val(args, "--groups")
        .map(|g| split_list(&g))
        .unwrap_or_else(|| vec!["Energy Model".to_string(), "SoC Stats".to_string()]);
    let idle_secs: u64 = arg_val(args, "--idle-secs").and_then(|v| v.parse().ok()).unwrap_or(10);
    let burn_secs: u64 = arg_val(args, "--burn-secs").and_then(|v| v.parse().ok()).unwrap_or(30);
    let burn_threads: usize = arg_val(args, "--burn-threads").and_then(|v| v.parse().ok()).unwrap_or(4);
    let out_path = arg_val(args, "--out");

    let io = load_ioreport();
    let mut out_lines: Vec<String> = Vec::new();
    out_lines.push("group\tsubgroup\tname\tdriver\tunit\tv_idle_start\tv_burn_start\tv_burn_end\tv_idle2_end\trate_idle_w\trate_burn_w\trate_idle2_w\trate_idle_raw_s\trate_burn_raw_s\trate_idle2_raw_s".to_string());

    for group in &groups {
        eprintln!("[watch] group {:?}: subscribing", group);
        let sub = make_sub(&io, group);
        // baseline (discard warm sample inside snapshot sequence)
        let _ = snapshot(&io, &sub);
        let t0 = Instant::now();
        let s0 = snapshot(&io, &sub);
        std::thread::sleep(Duration::from_secs(idle_secs));
        let s1 = snapshot(&io, &sub);
        let dt_idle = t0.elapsed().as_secs_f64();

        // CPU burn
        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();
        for _ in 0..burn_threads {
            let stop_c = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut x: u64 = 0x1234_5678_9abc_def0;
                while !stop_c.load(Ordering::Relaxed) {
                    for _ in 0..100_000 {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        x ^= x >> 33;
                    }
                }
                std::hint::black_box(x);
            }));
        }
        eprintln!("[watch] group {:?}: burning {} threads for {}s", group, burn_threads, burn_secs);
        let tb = Instant::now();
        std::thread::sleep(Duration::from_secs(burn_secs));
        let s2 = snapshot(&io, &sub);
        let dt_burn = tb.elapsed().as_secs_f64();
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            let _ = h.join();
        }

        let ti = Instant::now();
        std::thread::sleep(Duration::from_secs(idle_secs));
        let s3 = snapshot(&io, &sub);
        let dt_idle2 = ti.elapsed().as_secs_f64();

        let mut rows: Vec<(f64, String)> = Vec::new();
        for (k, v3) in &s3 {
            let (v0, v1, v2) = match (s0.get(k), s1.get(k), s2.get(k)) {
                (Some(a), Some(b), Some(c)) => (a, b, c),
                _ => continue,
            };
            let r_idle = (v1.value - v0.value) as f64 / dt_idle;
            let r_burn = (v2.value - v1.value) as f64 / dt_burn;
            let r_idle2 = (v3.value - v2.value) as f64 / dt_idle2;
            let w_idle = rate_w(v1, v0, dt_idle);
            let w_burn = rate_w(v2, v1, dt_burn);
            let w_idle2 = rate_w(v3, v2, dt_idle2);
            let f = |x: Option<f64>| x.map(|v| format!("{:.4}", v)).unwrap_or_else(|| "".to_string());
            let line = format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}",
                v3.group, v3.subgroup, v3.name, v3.driver, v3.unit,
                v0.value, v1.value, v2.value, v3.value,
                f(w_idle), f(w_burn), f(w_idle2), r_idle, r_burn, r_idle2
            );
            let score = w_burn.unwrap_or(0.0).abs() + (r_burn - r_idle2).abs() * 0.0;
            rows.push((score, line));
            out_lines.push(rows.last().unwrap().1.clone());
        }
        rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        println!("=== group {:?}: top channels by burn-window watts (dt_idle={:.1}s dt_burn={:.1}s dt_idle2={:.1}s) ===", group, dt_idle, dt_burn, dt_idle2);
        for (_, line) in rows.iter().take(25) {
            println!("{}", line);
        }
        cf_release(sub.channels);
    }

    if let Some(p) = out_path {
        let mut f = std::fs::File::create(&p).expect("create out file");
        for l in &out_lines {
            let _ = writeln!(f, "{}", l);
        }
        eprintln!("[watch] wrote {}", p);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("daemon");
    let rest: Vec<String> = args.iter().skip(2).cloned().collect();
    match mode {
        "sampler" => mode_sampler(&rest),
        #[cfg(unix)]
        "daemon" => unix_daemon::mode_daemon(&rest),
        #[cfg(unix)]
        "consume" => unix_daemon::mode_consume(&rest),
        #[cfg(target_os = "macos")]
        "watch" => mode_watch(&rest),
        other => {
            eprintln!("mode {other} is unavailable on this platform");
            std::process::exit(2);
        }
    }
}
