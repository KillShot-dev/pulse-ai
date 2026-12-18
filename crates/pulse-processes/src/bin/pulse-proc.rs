//! Process tools: snapshot / signing / genealogy as JSON.
//!
//! Usage:
//!   pulse-proc snapshot [interval_secs] [top_n]
//!   pulse-proc signing <pid> [pid...]
//!   pulse-proc signing-path <path>
//!   pulse-proc genealogy <pid>
//!   pulse-proc timebase
#[cfg(target_os = "macos")]
use pulse_processes::{genealogy, signing};
use pulse_processes::Collector;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("snapshot") => {
            let interval: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(2.0);
            let top_n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(25);
            let mut collector = Collector::new();
            let _ = collector.collect(); // prime the CPU-delta bookkeeping
            std::thread::sleep(std::time::Duration::from_secs_f64(interval));
            let procs = collector.collect();
            let total = procs.len();
            let items: Vec<String> = procs.iter().take(top_n).map(|p| p.to_json()).collect();
            println!(
                "{{\"count\":{total},\"processes\":[{}]}}",
                items.join(",")
            );
        }
        #[cfg(target_os = "macos")]
        Some("signing") => {
            let mut outs = Vec::new();
            for a in &args[1..] {
                if let Ok(pid) = a.parse::<i32>() {
                    let info = signing::signing_for_pid(pid);
                    outs.push(format!(
                        "{{\"pid\":{},\"identifier\":{},\"team_id\":{},\"route\":\"{}\",\"status\":{}}}",
                        pid,
                        opt(&info.identifier),
                        opt(&info.team_id),
                        pulse_processes::json_esc(&info.route),
                        info.status
                    ));
                }
            }
            println!("[{}]", outs.join(","));
        }
        #[cfg(target_os = "macos")]
        Some("signing-path") => {
            if let Some(path) = args.get(1) {
                let info = signing::signing_for_path(path);
                println!(
                    "{{\"path\":\"{}\",\"identifier\":{},\"team_id\":{},\"route\":\"{}\",\"status\":{}}}",
                    pulse_processes::json_esc(path),
                    opt(&info.identifier),
                    opt(&info.team_id),
                    pulse_processes::json_esc(&info.route),
                    info.status
                );
            }
        }
        #[cfg(target_os = "macos")]
        Some("genealogy") => {
            if let Some(pid) = args.get(1).and_then(|s| s.parse::<i32>().ok()) {
                let chain = genealogy(pid);
                let items: Vec<String> = chain
                    .iter()
                    .map(|(pid, ppid, name)| {
                        format!(
                            "{{\"pid\":{},\"ppid\":{},\"name\":\"{}\"}}",
                            pid,
                            ppid,
                            pulse_processes::json_esc(name)
                        )
                    })
                    .collect();
                println!("[{}]", items.join(","));
            }
        }
        #[cfg(target_os = "macos")]
        Some("timebase") => {
            let (n, d) = pulse_processes::timebase_ratio();
            println!("{{\"numer\":{n},\"denom\":{d},\"ticks_to_seconds\":{}}}", pulse_processes::ticks_to_seconds());
        }
        Some("verdict") => {
            if let Some(pid) = args.get(1).and_then(|s| s.parse::<i32>().ok()) {
                println!("{}", pulse_processes::verdict::verdict_for_pid(pid).to_json());
            }
        }
        _ => {
            eprintln!("usage: pulse-proc snapshot|signing|signing-path|genealogy|timebase");
            std::process::exit(2);
        }
    }
}

#[cfg(target_os = "macos")]
fn opt(v: &Option<String>) -> String {
    match v {
        Some(s) => format!("\"{}\"", pulse_processes::json_esc(s)),
        None => "null".to_string(),
    }
}
