//! Scan the model stores and print the inventory as JSON, plus the
//! Ollama cross-check against /api/tags (names + sizes + quant levels).
//! Usage: pulse-ai-inventory [home]
use pulse_ai::engines::OLLAMA_PORT;
use pulse_ai::inventory;
use std::path::PathBuf;

fn main() {
    let home = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()));
    let (entries, ollama) = inventory::scan_all(&home);
    println!("{{\"inventory\":{},\"ollama_blob_total_bytes\":{},\"ollama_orphan_blob_bytes\":{}}}",
        inventory::entries_to_json(&entries), ollama.total_blob_bytes, ollama.orphan_blob_bytes);

    // Cross-check vs /api/tags on the local Ollama.
    match pulse_ai::http::get("127.0.0.1", OLLAMA_PORT, "/api/tags", std::time::Duration::from_secs(3)) {
        Ok(resp) if resp.status == 200 => {
            let text = String::from_utf8_lossy(&resp.body).into_owned();
            if let Ok(tags) = pulse_ai::json::parse(&text) {
                if let Some(models) = tags.get("models").and_then(|m| m.as_arr()) {
                    println!("tags_count={}", models.len());
                    for m in models {
                        let name = m.get("name").and_then(|s| s.as_str()).unwrap_or("?");
                        let size = m.get("size").and_then(|n| n.as_u64()).unwrap_or(0);
                        let quant = m
                            .get("details")
                            .and_then(|d| d.get("quantization_level"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("-");
                        let inv = entries.iter().find(|e| e.source == "ollama" && e.name == name);
                        match inv {
                            Some(e) => println!(
                                "tag {name}: tags_size={size} inventory_size={} diff={} quant={quant}",
                                e.size_bytes,
                                size as i64 - e.size_bytes as i64
                            ),
                            None => println!("tag {name}: tags_size={size} inventory_size=MISSING quant={quant}"),
                        }
                    }
                    let inv_count = entries.iter().filter(|e| e.source == "ollama").count();
                    println!("inventory_ollama_count={inv_count}");
                }
            }
        }
        Ok(resp) => println!("tags_unavailable status={}", resp.status),
        Err(e) => println!("tags_unavailable error={e}"),
    }
}
