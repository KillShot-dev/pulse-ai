//! Engine clients — a Rust port of the Swift build's AIEngines.swift.
//!
//! Method parity with the Swift build (the reference of record):
//!  - Ollama: GET /api/ps + /api/version. Passive tok/s does not exist —
//!    Ollama reports throughput only inside its own responses, so the
//!    poll reports throughput as unavailable, never invented. A live
//!    tok/s is available only by measuring a generation you drive
//!    (see `measure_ollama_generation`).
//!  - LM Studio: GET /api/v0/models; loaded = state == "loaded". Same
//!    response-embedded-only throughput situation.
//!  - llama.cpp: GET /health (must say ok), /slots, /metrics. Tok/s from
//!    the Prometheus gauges with the Swift build's exact fallback order:
//!    tokens_predicted_total / tokens_predicted_seconds_total, then the
//!    predicted_tokens_seconds gauge, then tokens_per_second.
//!  - MLX (mlx-lm): GET /v1/models is the health signal; no live
//!    telemetry exists upstream — presence only.
//!
//! Probes are host-parameterized (multi-Mac): the Swift build hardcodes
//! loopback for the local app; this crate takes the host as a parameter
//! so the same probes can be aimed at tailnet peers. Any failure
//! degrades to an offline status with a plain error summary — polls
//! never panic.

use crate::http;
use crate::json::{esc, opt_f64, opt_str, opt_u64, Json};
use std::time::{Duration, Instant};

pub const OLLAMA_PORT: u16 = 11434;
pub const LMSTUDIO_PORT: u16 = 1234;
/// llama.cpp is probed on 8081, not its upstream default 8080:
/// production (the Studio's llama.cpp lane) serves on loopback
/// :8081. Corrected Dec 9, 2026 — the probe previously aimed at
/// 8080, where production never answers. 8080 remains MLX's port,
/// so the two probes no longer collide.
pub const LLAMACPP_PORT: u16 = 8081;
pub const MLX_PORT: u16 = 8080;

pub const POLL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default)]
pub struct LoadedModel {
    pub engine: String,
    pub name: String,
    pub quantization: Option<String>,
    pub parameter_size: Option<String>,
    pub size_bytes: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub context_length: Option<u64>,
    pub kv_cache_usage_ratio: Option<f64>,
    pub expires_at: Option<String>,
}

impl LoadedModel {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"engine\":\"{}\",\"name\":\"{}\",\"quantization\":{},\"parameter_size\":{},\"size_bytes\":{},\"memory_bytes\":{},\"context_length\":{},\"kv_cache_usage_ratio\":{},\"expires_at\":{}}}",
            esc(&self.engine),
            esc(&self.name),
            opt_str(self.quantization.as_deref()),
            opt_str(self.parameter_size.as_deref()),
            opt_u64(self.size_bytes),
            opt_u64(self.memory_bytes),
            opt_u64(self.context_length),
            opt_f64(self.kv_cache_usage_ratio),
            opt_str(self.expires_at.as_deref()),
        )
    }
}

#[derive(Debug, Clone)]
pub struct EngineStatus {
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub online: bool,
    pub version: Option<String>,
    pub latency_ms: Option<f64>,
    pub loaded_models: Vec<LoadedModel>,
    pub requests_in_flight: Option<u64>,
    pub requests_queued: Option<u64>,
    /// (tokens_per_second, provenance, method_note)
    pub throughput_tps: Option<f64>,
    pub throughput_provenance: String,
    pub throughput_note: String,
    pub error: Option<String>,
}

impl EngineStatus {
    /// Offline status. Public so the app's poll scheduler can
    /// synthesize an offline result without issuing a probe — the
    /// shared-port dedupe (Neon 038 R62): IF llama.cpp and MLX are
    /// ever configured on the same port, MLX is reported offline
    /// with the reason instead of being probed (its /v1/models
    /// probe would hit llama.cpp and could be misread as MLX being
    /// online). Since Dec 9, 2026 the ports differ (llama.cpp 8081,
    /// MLX 8080), so the scheduler normally probes MLX directly.
    pub fn offline(kind: &str, host: &str, port: u16, error: String, note: &str) -> Self {
        EngineStatus {
            kind: kind.to_string(),
            host: host.to_string(),
            port,
            online: false,
            version: None,
            latency_ms: None,
            loaded_models: Vec::new(),
            requests_in_flight: None,
            requests_queued: None,
            throughput_tps: None,
            throughput_provenance: "unavailable".to_string(),
            throughput_note: note.to_string(),
            error: Some(error),
        }
    }
    pub fn to_json(&self) -> String {
        let models: Vec<String> = self.loaded_models.iter().map(|m| m.to_json()).collect();
        format!(
            "{{\"kind\":\"{}\",\"host\":\"{}\",\"port\":{},\"online\":{},\"version\":{},\"latency_ms\":{},\"loaded_models\":[{}],\"requests_in_flight\":{},\"requests_queued\":{},\"throughput\":{{\"tokens_per_second\":{},\"provenance\":\"{}\",\"method_note\":\"{}\"}},\"error\":{}}}",
            esc(&self.kind),
            esc(&self.host),
            self.port,
            self.online,
            opt_str(self.version.as_deref()),
            opt_f64(self.latency_ms),
            models.join(","),
            opt_u64(self.requests_in_flight),
            opt_u64(self.requests_queued),
            opt_f64(self.throughput_tps),
            esc(&self.throughput_provenance),
            esc(&self.throughput_note),
            opt_str(self.error.as_deref()),
        )
    }
}

fn get_json(host: &str, port: u16, path: &str) -> Result<Json, String> {
    let resp = http::get(host, port, path, POLL_TIMEOUT)?;
    if resp.status != 200 {
        return Err(format!("HTTP {}", resp.status));
    }
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    crate::json::parse(&text).map_err(|e| format!("json: {e}"))
}

// MARK: - Ollama

pub fn poll_ollama(host: &str) -> EngineStatus {
    poll_ollama_opts(host, true)
}

/// Neon 038 R62: with `fetch_version` false, the /api/version
/// request is skipped and the returned status has version None —
/// the caller substitutes the version it cached from an earlier
/// poll. The version only changes when the server restarts, which
/// also produces an offline transition, so caching it until the
/// next offline transition loses nothing.
pub fn poll_ollama_opts(host: &str, fetch_version: bool) -> EngineStatus {
    let started = Instant::now();
    let ps = match get_json(host, OLLAMA_PORT, "/api/ps") {
        Ok(v) => v,
        Err(e) => {
            return EngineStatus::offline("ollama", host, OLLAMA_PORT, e,
                "Ollama reports tok/s only inside its own responses");
        }
    };
    let latency = started.elapsed().as_secs_f64() * 1000.0;
    let version = if fetch_version {
        get_json(host, OLLAMA_PORT, "/api/version")
            .ok()
            .and_then(|v| v.get("version").and_then(|s| s.as_str().map(|s| s.to_string())))
    } else {
        None
    };
    let mut models = Vec::new();
    if let Some(arr) = ps.get("models").and_then(|m| m.as_arr()) {
        for m in arr {
            let details = m.get("details");
            models.push(LoadedModel {
                engine: "ollama".into(),
                name: m
                    .get("name")
                    .and_then(|s| s.as_str())
                    .or_else(|| m.get("model").and_then(|s| s.as_str()))
                    .unwrap_or("unknown")
                    .to_string(),
                quantization: details
                    .and_then(|d| d.get("quantization_level"))
                    .and_then(|s| s.as_str().map(|s| s.to_string())),
                parameter_size: details
                    .and_then(|d| d.get("parameter_size"))
                    .and_then(|s| s.as_str().map(|s| s.to_string())),
                size_bytes: m.get("size").and_then(|n| n.as_u64()),
                memory_bytes: m.get("size_vram").and_then(|n| n.as_u64()),
                context_length: m.get("context_length").and_then(|n| n.as_u64()),
                kv_cache_usage_ratio: None,
                expires_at: m.get("expires_at").and_then(|s| s.as_str().map(|s| s.to_string())),
            });
        }
    }
    EngineStatus {
        kind: "ollama".into(),
        host: host.into(),
        port: OLLAMA_PORT,
        online: true,
        version,
        latency_ms: Some(latency),
        loaded_models: models,
        requests_in_flight: None,
        requests_queued: None,
        throughput_tps: None,
        throughput_provenance: "unavailable".into(),
        throughput_note: "Ollama reports tok/s only inside its own responses".into(),
        error: None,
    }
}

// MARK: - LM Studio

pub fn poll_lmstudio(host: &str) -> EngineStatus {
    let started = Instant::now();
    let resp = match get_json(host, LMSTUDIO_PORT, "/api/v0/models") {
        Ok(v) => v,
        Err(e) => {
            return EngineStatus::offline("lmstudio", host, LMSTUDIO_PORT, e,
                "LM Studio reports tok/s only inside its own responses");
        }
    };
    let latency = started.elapsed().as_secs_f64() * 1000.0;
    let mut models = Vec::new();
    if let Some(arr) = resp.get("data").and_then(|d| d.as_arr()) {
        for m in arr {
            if m.get("state").and_then(|s| s.as_str()) != Some("loaded") {
                continue;
            }
            models.push(LoadedModel {
                engine: "lmstudio".into(),
                name: m.get("id").and_then(|s| s.as_str()).unwrap_or("unknown").to_string(),
                quantization: m.get("quantization").and_then(|s| s.as_str().map(|s| s.to_string())),
                parameter_size: m.get("arch").and_then(|s| s.as_str().map(|s| s.to_string())),
                size_bytes: None,
                memory_bytes: None,
                context_length: m.get("max_context_length").and_then(|n| n.as_u64()),
                kv_cache_usage_ratio: None,
                expires_at: None,
            });
        }
    }
    EngineStatus {
        kind: "lmstudio".into(),
        host: host.into(),
        port: LMSTUDIO_PORT,
        online: true,
        version: None,
        latency_ms: Some(latency),
        loaded_models: models,
        requests_in_flight: None,
        requests_queued: None,
        throughput_tps: None,
        throughput_provenance: "unavailable".into(),
        throughput_note: "LM Studio reports tok/s only inside its own responses".into(),
        error: None,
    }
}

// MARK: - llama.cpp

/// Minimal Prometheus exposition parser — same semantics as the Swift
/// build: `name{labels} value` lines, comments skipped, last value wins.
pub fn parse_prometheus(text: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(sp) = line.rfind(' ') else { continue };
        let Ok(value) = line[sp + 1..].parse::<f64>() else { continue };
        let mut name = &line[..sp];
        if let Some(brace) = name.find('{') {
            name = &name[..brace];
        }
        if let Some(slot) = out.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value;
        } else {
            out.push((name.to_string(), value));
        }
    }
    out
}

/// The Swift parser's deterministic selection: exact name first, then
/// shortest containing name, then lexicographic.
pub fn prometheus_first(gauges: &[(String, f64)], needle: &str) -> Option<f64> {
    let mut matches: Vec<&(String, f64)> = gauges.iter().filter(|(n, _)| n.contains(needle)).collect();
    if matches.is_empty() {
        return None;
    }
    matches.sort_by(|a, b| {
        let a_exact = a.0 == needle;
        let b_exact = b.0 == needle;
        if a_exact != b_exact {
            return if a_exact { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        if a.0.len() != b.0.len() {
            return a.0.len().cmp(&b.0.len());
        }
        a.0.cmp(&b.0)
    });
    Some(matches[0].1)
}

pub fn poll_llamacpp(host: &str) -> EngineStatus {
    let started = Instant::now();
    let health = match get_json(host, LLAMACPP_PORT, "/health") {
        Ok(v) => v,
        Err(e) => {
            return EngineStatus::offline("llamacpp", host, LLAMACPP_PORT, e,
                "llama-server not started with --metrics, or no generation yet");
        }
    };
    if health.get("status").and_then(|s| s.as_str()) != Some("ok") {
        return EngineStatus::offline("llamacpp", host, LLAMACPP_PORT,
            "health check did not report ok".into(),
            "llama-server not started with --metrics, or no generation yet");
    }
    let latency = started.elapsed().as_secs_f64() * 1000.0;
    let mut status = EngineStatus {
        kind: "llamacpp".into(),
        host: host.into(),
        port: LLAMACPP_PORT,
        online: true,
        version: None,
        latency_ms: Some(latency),
        loaded_models: Vec::new(),
        requests_in_flight: None,
        requests_queued: None,
        throughput_tps: None,
        throughput_provenance: "unavailable".into(),
        throughput_note: "llama-server not started with --metrics, or no generation yet".into(),
        error: None,
    };
    // Slots
    if let Ok(slots) = get_json(host, LLAMACPP_PORT, "/slots") {
        if let Some(arr) = slots.as_arr() {
            status.requests_in_flight = Some(
                arr.iter()
                    .filter(|s| s.get("is_processing").and_then(|b| b.as_bool()) == Some(true))
                    .count() as u64,
            );
            if let Some(first) = arr.first() {
                let ctx = first
                    .get("n_ctx")
                    .and_then(|n| n.as_u64())
                    .or_else(|| first.get("params").and_then(|p| p.get("n_ctx")).and_then(|n| n.as_u64()));
                status.loaded_models.push(LoadedModel {
                    engine: "llamacpp".into(),
                    name: "llama.cpp (slot context)".into(),
                    context_length: ctx,
                    ..Default::default()
                });
            }
        }
    }
    // Metrics
    if let Ok(resp) = http::get(host, LLAMACPP_PORT, "/metrics", POLL_TIMEOUT) {
        if resp.status == 200 {
            let text = String::from_utf8_lossy(&resp.body).into_owned();
            let gauges = parse_prometheus(&text);
            if let Some(kv) = prometheus_first(&gauges, "kv_cache_usage_ratio") {
                if let Some(m) = status.loaded_models.first_mut() {
                    m.kv_cache_usage_ratio = Some(kv);
                }
            }
            if let Some(p) = prometheus_first(&gauges, "requests_processing") {
                status.requests_in_flight = Some(p as u64);
            }
            if let Some(d) = prometheus_first(&gauges, "requests_deferred") {
                status.requests_queued = Some(d as u64);
            }
            let tps = prometheus_first(&gauges, "tokens_predicted_seconds_total")
                .and_then(|total| {
                    let tokens = prometheus_first(&gauges, "tokens_predicted_total")?;
                    if total > 0.0 {
                        Some(tokens / total)
                    } else {
                        None
                    }
                })
                .or_else(|| prometheus_first(&gauges, "predicted_tokens_seconds"))
                .or_else(|| prometheus_first(&gauges, "tokens_per_second"));
            if let Some(tps) = tps {
                status.throughput_tps = Some(tps);
                status.throughput_provenance = "measured".into();
                status.throughput_note = "llama.cpp /metrics".into();
            }
        }
    }
    status
}

// MARK: - MLX

pub fn poll_mlx(host: &str) -> EngineStatus {
    let started = Instant::now();
    let resp = match get_json(host, MLX_PORT, "/v1/models") {
        Ok(v) => v,
        Err(e) => {
            return EngineStatus::offline("mlx", host, MLX_PORT, e,
                "MLX exposes no live telemetry; presence only");
        }
    };
    let latency = started.elapsed().as_secs_f64() * 1000.0;
    let mut models = Vec::new();
    if let Some(arr) = resp.get("data").and_then(|d| d.as_arr()) {
        for m in arr {
            models.push(LoadedModel {
                engine: "mlx".into(),
                name: m.get("id").and_then(|s| s.as_str()).unwrap_or("mlx model").to_string(),
                ..Default::default()
            });
        }
    }
    EngineStatus {
        kind: "mlx".into(),
        host: host.into(),
        port: MLX_PORT,
        online: true,
        version: None,
        latency_ms: Some(latency),
        loaded_models: models,
        requests_in_flight: None,
        requests_queued: None,
        throughput_tps: None,
        throughput_provenance: "unavailable".into(),
        throughput_note: "MLX exposes no live telemetry; presence only".into(),
        error: None,
    }
}

// MARK: - Driven generation measurement (Ollama)

#[derive(Debug, Clone)]
pub struct GenerationMeasurement {
    pub model: String,
    pub eval_count: u64,
    pub eval_duration_ns: u64,
    pub prompt_eval_count: u64,
    /// eval_count / eval_duration — the response's own ground truth.
    pub ground_truth_tps: f64,
    /// (eval_count - 1) / (last-token arrival - first-token arrival),
    /// measured from the stream on this side of the socket.
    pub streamed_tps: Option<f64>,
    pub first_token_latency_s: f64,
    pub total_s: f64,
}

impl GenerationMeasurement {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"model\":\"{}\",\"eval_count\":{},\"eval_duration_ns\":{},\"prompt_eval_count\":{},\"ground_truth_tps\":{},\"streamed_tps\":{},\"first_token_latency_s\":{},\"total_s\":{}}}",
            esc(&self.model),
            self.eval_count,
            self.eval_duration_ns,
            self.prompt_eval_count,
            opt_f64(Some(self.ground_truth_tps)),
            opt_f64(self.streamed_tps),
            opt_f64(Some(self.first_token_latency_s)),
            opt_f64(Some(self.total_s)),
        )
    }
}

/// Unload a loaded Ollama model immediately (`keep_alive: 0`) to reclaim unified memory / VRAM.
pub fn unload_ollama_model(host: &str, model: &str) -> Result<(), String> {
    if model.trim().is_empty() {
        return Err("model name is empty".into());
    }
    let body = format!("{{\"model\":\"{}\",\"keep_alive\":0}}", esc(model.trim()));
    let resp = http::request(
        host,
        OLLAMA_PORT,
        "POST",
        "/api/generate",
        Some(body.as_bytes()),
        Duration::from_secs(10),
    )?;
    if resp.status == 200 {
        Ok(())
    } else {
        Err(format!("Ollama returned HTTP {}", resp.status))
    }
}

/// Drive one streaming generation on Ollama and measure tok/s two ways:
/// from the response's own eval counters (ground truth) and from token
/// arrival times observed on the stream (independent measurement).
pub fn measure_ollama_generation(
    host: &str,
    model: &str,
    prompt: &str,
    num_predict: u32,
) -> Result<GenerationMeasurement, String> {
    let body = format!(
        "{{\"model\":\"{}\",\"prompt\":\"{}\",\"stream\":true,\"options\":{{\"num_predict\":{}}}}}",
        esc(model),
        esc(prompt),
        num_predict
    );
    let started = Instant::now();
    let mut first_token: Option<Instant> = None;
    let mut last_token: Option<Instant> = None;
    let mut final_chunk: Option<Json> = None;
    let status = http::post_stream_lines(
        host,
        OLLAMA_PORT,
        "/api/generate",
        body.as_bytes(),
        Duration::from_secs(300),
        |line, at| {
            if let Ok(chunk) = crate::json::parse(line) {
                // Token chunks carry "response" text — or, for
                // thinking models, "thinking" text while they reason
                // (the eval counters count both). Either marks a
                // generated-token arrival.
                let has_text = ["response", "thinking"].iter().any(|field| {
                    chunk
                        .get(field)
                        .and_then(|r| r.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                });
                if has_text {
                    if first_token.is_none() {
                        first_token = Some(at);
                    }
                    last_token = Some(at);
                }
                if chunk.get("done").and_then(|d| d.as_bool()) == Some(true) {
                    final_chunk = Some(chunk);
                }
            }
        },
    )?;
    if status != 200 {
        return Err(format!("generate returned HTTP {status}"));
    }
    let total_s = started.elapsed().as_secs_f64();
    let fin = final_chunk.ok_or("no done chunk in stream")?;
    let eval_count = fin.get("eval_count").and_then(|n| n.as_u64()).ok_or("no eval_count")?;
    let eval_duration_ns = fin
        .get("eval_duration")
        .and_then(|n| n.as_u64())
        .ok_or("no eval_duration")?;
    let prompt_eval_count = fin.get("prompt_eval_count").and_then(|n| n.as_u64()).unwrap_or(0);
    let ground_truth_tps = eval_count as f64 / (eval_duration_ns as f64 / 1e9);
    let streamed_tps = match (first_token, last_token) {
        (Some(f), Some(l)) if eval_count > 1 => {
            let span = l.duration_since(f).as_secs_f64();
            if span > 0.0 {
                Some((eval_count - 1) as f64 / span)
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(GenerationMeasurement {
        model: model.to_string(),
        eval_count,
        eval_duration_ns,
        prompt_eval_count,
        ground_truth_tps,
        streamed_tps,
        first_token_latency_s: first_token
            .map(|f| f.duration_since(started).as_secs_f64())
            .unwrap_or(0.0),
        total_s,
    })
}
