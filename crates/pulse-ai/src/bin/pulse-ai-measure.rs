//! Drive one Ollama generation and print the two tok/s measurements
//! (stream-observed vs the response's own eval counters).
//! Usage: pulse-ai-measure [host] [model] [num_predict]
use pulse_ai::engines;

fn main() {
    let mut args = std::env::args().skip(1);
    let host = args.next().unwrap_or_else(|| "127.0.0.1".to_string());
    let model = args.next().unwrap_or_else(|| "qwen3.8:27b".to_string());
    let num_predict: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(200);
    let prompt = "Write a detailed explanation of how the seasons change over the year, \
                  covering the tilt of the Earth, the solstices and equinoxes, and how \
                  latitude changes what a place experiences.";
    match engines::measure_ollama_generation(&host, &model, prompt, num_predict) {
        Ok(m) => println!("{}", m.to_json()),
        Err(e) => {
            eprintln!("measurement failed: {e}");
            std::process::exit(1);
        }
    }
}
