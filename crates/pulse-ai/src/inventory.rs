//! Model-library inventory — scans the stores the Swift build's
//! ModelLibrary.swift scans: Ollama's blob store (accounted per model
//! via its manifests, rather than the Swift v1's per-blob listing —
//! sizes still add up, and each entry is a user-meaningful model),
//! LM Studio's model folders, the Hugging Face hub cache, and loose
//! GGUFs in ~/models. Read-only; sizes are logical file sizes.

use crate::json::{esc, opt_str, Json};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct InventoryEntry {
    pub name: String,
    pub size_bytes: u64,
    pub source: String, // ollama | lmstudio | huggingface | mlx | loose-gguf
    pub detail: Option<String>, // quantization / format where parseable
    pub path: String,
}

impl InventoryEntry {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"name\":\"{}\",\"size_bytes\":{},\"source\":\"{}\",\"detail\":{},\"path\":\"{}\"}}",
            esc(&self.name),
            self.size_bytes,
            esc(&self.source),
            opt_str(self.detail.as_deref()),
            esc(&self.path),
        )
    }
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Recursive file walk with a depth cap; never follows symlinks.
fn walk_files(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            } else if ft.is_dir() {
                if depth < max_depth {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() {
                out.push(path);
            }
        }
    }
    out
}

fn dir_size(root: &Path, max_depth: usize) -> u64 {
    walk_files(root, max_depth).iter().map(|p| file_size(p)).sum()
}

/// Pull a quantization token out of a model file name, where present
/// (Q4_K_M, Q8_0, UD-Q4_K_XL, F16, BF16, NVFP4, MXFP4 ...).
pub fn quant_from_filename(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    for tok in upper.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if tok.is_empty() {
            continue;
        }
        if (tok.starts_with('Q') || tok.starts_with("IQ"))
            && tok.len() >= 2
            && tok[1..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
        {
            return Some(tok.to_string());
        }
        if matches!(tok, "F16" | "F32" | "BF16" | "NVFP4" | "MXFP4" | "FP8" | "FP4") {
            return Some(tok.to_string());
        }
    }
    None
}

// MARK: - Ollama (per-model accounting via manifests)

pub struct OllamaInventory {
    pub entries: Vec<InventoryEntry>,
    /// blobs on disk not referenced by any manifest (bytes)
    pub orphan_blob_bytes: u64,
    pub total_blob_bytes: u64,
}

pub fn scan_ollama(root: &Path) -> OllamaInventory {
    let mut result = OllamaInventory { entries: Vec::new(), orphan_blob_bytes: 0, total_blob_bytes: 0 };
    if !root.exists() {
        return result;
    }
    let blobs_dir = root.join("blobs");
    let mut referenced: std::collections::HashSet<String> = std::collections::HashSet::new();
    let manifests_dir = root.join("manifests");
    for manifest_path in walk_files(&manifests_dir, 6) {
        let Ok(text) = std::fs::read_to_string(&manifest_path) else { continue };
        let Ok(manifest) = crate::json::parse(&text) else { continue };
        // Model name from the path below manifests/:
        // registry.ollama.ai/<namespace>/<name>/<tag>
        let rel = manifest_path
            .strip_prefix(&manifests_dir)
            .unwrap_or(&manifest_path)
            .to_string_lossy()
            .replace('\\', "/");
        let parts: Vec<&str> = rel.split('/').collect();
        let name = if parts.len() >= 4 {
            let (ns, model, tag) = (parts[parts.len() - 3], parts[parts.len() - 2], parts[parts.len() - 1]);
            if ns == "library" {
                format!("{model}:{tag}")
            } else {
                format!("{ns}/{model}:{tag}")
            }
        } else {
            rel.clone()
        };
        let mut size: u64 = 0;
        let mut digests: Vec<String> = Vec::new();
        if let Some(cfg) = manifest.get("config") {
            if let Some(d) = cfg.get("digest").and_then(|s| s.as_str()) {
                digests.push(d.to_string());
            }
        }
        if let Some(layers) = manifest.get("layers").and_then(|l| l.as_arr()) {
            for layer in layers {
                if let Some(d) = layer.get("digest").and_then(|s| s.as_str()) {
                    digests.push(d.to_string());
                }
            }
        }
        for d in &digests {
            referenced.insert(d.clone());
            let blob = blobs_dir.join(d.replace(':', "-"));
            size += file_size(&blob);
        }
        // detail: the config blob carries the model format in newer Ollama
        let mut detail = None;
        if let Some(cfg) = manifest.get("config") {
            if let Some(d) = cfg.get("digest").and_then(|s| s.as_str()) {
                let blob = blobs_dir.join(d.replace(':', "-"));
                if let Ok(cfg_text) = std::fs::read_to_string(&blob) {
                    if let Ok(cfg_json) = crate::json::parse(&cfg_text) {
                        detail = cfg_json
                            .get("model_format")
                            .and_then(|s| s.as_str().map(|s| s.to_string()))
                            .or_else(|| {
                                cfg_json.get("format").and_then(|s| s.as_str().map(|s| s.to_string()))
                            });
                    }
                }
            }
        }
        result.entries.push(InventoryEntry {
            name,
            size_bytes: size,
            source: "ollama".into(),
            detail,
            path: manifest_path.to_string_lossy().into_owned(),
        });
    }
    // Blob accounting: total vs referenced
    for blob in walk_files(&blobs_dir, 1) {
        let size = file_size(&blob);
        result.total_blob_bytes += size;
        let fname = blob.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // blob files are named sha256-<hex>; manifest digests are sha256:<hex>
        let digest = fname.replacen('-', ":", 1);
        if !referenced.contains(&digest) {
            result.orphan_blob_bytes += size;
        }
    }
    result
}

// MARK: - LM Studio

pub fn scan_lmstudio(roots: &[PathBuf]) -> Vec<InventoryEntry> {
    let mut out = Vec::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        for path in walk_files(root, 5) {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext != "gguf" && ext != "safetensors" {
                continue;
            }
            let size = file_size(&path);
            if size == 0 {
                continue;
            }
            let fname = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            out.push(InventoryEntry {
                name: fname.clone(),
                size_bytes: size,
                source: "lmstudio".into(),
                detail: quant_from_filename(&fname),
                path: path.to_string_lossy().into_owned(),
            });
        }
    }
    out
}

// MARK: - Hugging Face hub cache

pub fn scan_huggingface(root: &Path) -> Vec<InventoryEntry> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    for entry in rd.flatten() {
        let path = entry.path();
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || !fname.starts_with("models--") {
            continue;
        }
        let size = dir_size(&path, 5);
        if size == 0 {
            continue;
        }
        let name = fname
            .trim_start_matches("models--")
            .replacen("--", "/", 1);
        let source = if name.starts_with("mlx-community/") { "mlx" } else { "huggingface" };
        out.push(InventoryEntry {
            detail: quant_from_filename(&name),
            name,
            size_bytes: size,
            source: source.into(),
            path: path.to_string_lossy().into_owned(),
        });
    }
    out
}

// MARK: - Loose GGUFs

pub fn scan_loose_gguf(dir: &Path) -> Vec<InventoryEntry> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    for path in walk_files(dir, 1) {
        if path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("gguf")) != Some(true) {
            continue;
        }
        let size = file_size(&path);
        if size == 0 {
            continue;
        }
        let fname = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        out.push(InventoryEntry {
            name: fname.clone(),
            size_bytes: size,
            source: "loose-gguf".into(),
            detail: quant_from_filename(&fname),
            path: path.to_string_lossy().into_owned(),
        });
    }
    out
}

/// Full scan of the standard stores under a home directory.
pub fn scan_all(home: &Path) -> (Vec<InventoryEntry>, OllamaInventory) {
    let ollama = scan_ollama(&home.join(".ollama/models"));
    let mut entries = ollama.entries.clone();
    let mut lm_roots = vec![
        home.join(".lmstudio/models"),
        home.join(".cache/lm-studio/models"),
        home.join("Library/Application Support/LM Studio/models"),
    ];
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        lm_roots.push(PathBuf::from(local_app_data).join("LM Studio").join("models"));
    }
    entries.extend(scan_lmstudio(&lm_roots));
    entries.extend(scan_huggingface(&home.join(".cache/huggingface/hub")));
    entries.extend(scan_loose_gguf(&home.join("models")));
    entries.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    (entries, ollama)
}

pub fn entries_to_json(entries: &[InventoryEntry]) -> String {
    let items: Vec<String> = entries.iter().map(|e| e.to_json()).collect();
    format!("[{}]", items.join(","))
}

// keep Json import used even if helpers change
#[allow(dead_code)]
fn _t(_: Option<&Json>) {}
