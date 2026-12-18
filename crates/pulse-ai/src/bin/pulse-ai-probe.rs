//! Poll all four engine kinds on a host and print JSON statuses.
//! Usage: pulse-ai-probe [host]   (default 127.0.0.1)
use pulse_ai::engines;

fn main() {
    let host = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1".to_string());
    let statuses = [
        engines::poll_ollama(&host),
        engines::poll_lmstudio(&host),
        engines::poll_llamacpp(&host),
        engines::poll_mlx(&host),
    ];
    let parts: Vec<String> = statuses.iter().map(|s| s.to_json()).collect();
    println!("[{}]", parts.join(","));
}
