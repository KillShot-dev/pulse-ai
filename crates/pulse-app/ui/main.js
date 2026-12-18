// Pulse AI v1.2 — Flagship Frontend
// Preserves Neon 038 rendering discipline: single visibility-gated rAF
// loop at ~1 Hz, change-gated DOM updates, disarmed SVG loaders when
// hidden/inactive, and section-gated data polls.
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const KB = 1024;
const MB = 1024 * KB;
const GB = 1024 * MB;
const TB = 1024 * GB;

const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent || "");
const MOD_GLYPH = isMac ? "⌘" : "Ctrl+";
const REVEAL_LABEL = isMac ? "Reveal in Finder" : "Reveal in Explorer";
const HOST_DEFAULT = isMac ? "This Mac" : "This PC";
document.documentElement.dataset.os = isMac ? "macos" : "windows";

function setText(el, text) {
  if (el && el.textContent !== text) el.textContent = text;
}
function fmt(n, digits) {
  return n === null || n === undefined || Number.isNaN(n) ? "—" : Number(n).toFixed(digits);
}
function fmtBytes(b) {
  if (b === null || b === undefined || Number.isNaN(b)) return "—";
  if (b >= TB) return (b / TB).toFixed(2) + " TB";
  if (b >= GB) return (b / GB).toFixed(2) + " GB";
  if (b >= MB) return (b / MB).toFixed(1) + " MB";
  if (b >= KB) return (b / KB).toFixed(0) + " KB";
  return Math.round(b) + " B";
}
function fmtRate(bps) {
  if (bps === null || bps === undefined || Number.isNaN(bps)) return "—";
  if (bps >= GB) return (bps / GB).toFixed(2) + " GB/s";
  if (bps >= MB) return (bps / MB).toFixed(2) + " MB/s";
  if (bps >= KB) return (bps / KB).toFixed(1) + " KB/s";
  return Math.round(bps) + " B/s";
}
function fmtPct(frac) {
  return frac === null || frac === undefined ? "—" : Math.round(frac * 100) + "%";
}
function fmtCpu(p) {
  return p === null || p === undefined ? "—" : Number(p).toFixed(1) + "%";
}
function fmtDuration(sec) {
  if (sec === null || sec === undefined) return "—";
  const s = Math.max(0, Math.floor(sec));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${r}s`;
  return `${r}s`;
}
function relTime(epochSec) {
  const d = Date.now() / 1000 - epochSec;
  if (d < 45) return "just now";
  if (d < 3600) return `${Math.max(1, Math.round(d / 60))}m ago`;
  if (d < 86400) return `${Math.round(d / 3600)}h ago`;
  return `${Math.round(d / 86400)}d ago`;
}
function fmtClock(epochSec, includeDate) {
  const d = new Date(epochSec * 1000);
  if (includeDate) {
    return d.toLocaleDateString(undefined, { month: "short", day: "numeric" }) +
      " " + d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
}
function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));
}

let toastTimer = null;
function toast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add("hidden"), 3400);
}

const ENGINE_NAMES = { ollama: "Ollama", lmstudio: "LM Studio", llamacpp: "llama.cpp", mlx: "MLX" };
const engineName = (k) => ENGINE_NAMES[k] || k;

// Adapt shortcut badges & platform copy for Windows 11 vs macOS
if (!isMac) {
  setText($("kbd-palette"), "Ctrl+K");
  document.querySelectorAll(".nav-kbd").forEach((el) => {
    el.textContent = el.textContent.replace("⌘", "Ctrl+");
  });
  document.querySelectorAll("input[type='search']").forEach((el) => {
    if (el.placeholder) el.placeholder = el.placeholder.replace("⌘F", "Ctrl+F");
  });
  setText($("smart-sub"), "Windows Storage API · hourly");
  setText($("live-icon-title"), "Live Taskbar & Tray Icon");
  setText(
    $("live-icon-desc"),
    "Draws live CPU/GPU arcs, waveform, Memory bar, and AI status directly onto the Windows taskbar and system tray icon."
  );
  setText($("sensor-matrix-title"), "Thermal Sensor Matrix");
  setText($("sensor-matrix-meta"), "NVIDIA NVML GPU die sensors");
  setText($("startup-title"), "Startup Items (Registry & Startup Folder)");
  setText(
    $("startup-trust-copy"),
    "Pulse reads Windows Run registry keys (HKCU/HKLM) and your Startup folder strictly read-only — no elevation or background driver required. Click Reveal to inspect any executable in File Explorer."
  );
  const stTabs = $("startup-tabs");
  if (stTabs) {
    stTabs.innerHTML =
      `<button class="tab active" data-source="all" type="button">All</button>` +
      `<button class="tab" data-source="User Startup (Registry)" type="button">User Registry</button>` +
      `<button class="tab" data-source="System Startup (Registry)" type="button">System Registry</button>` +
      `<button class="tab" data-source="User Startup Folder" type="button">Startup Folder</button>`;
  }
}

// --- SVG loader lifecycle (Neon 038 CPU discipline) -------------------------
function armLoader(img) {
  if (img && !img.getAttribute("src") && img.dataset.src) {
    img.setAttribute("src", img.dataset.src);
  }
}
function disarmLoader(img) {
  if (img && img.getAttribute("src")) img.removeAttribute("src");
}
document.querySelectorAll("[data-collecting] img, #ai-scan-loader").forEach(armLoader);

let uiHidden = false;
setInterval(() => {
  if (uiHidden) return;
  document.querySelectorAll("img[data-src]").forEach((img) => {
    if (document.hidden || img.classList.contains("hidden") ||
        img.closest(".hidden, .done, .view:not(.active)")) {
      disarmLoader(img);
    }
  });
}, 5000);

// --- theme ------------------------------------------------------------------
let appearanceMode = "system";
const schemeMQ = window.matchMedia("(prefers-color-scheme: light)");
function cssVar(name, fallback) {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
}
function applyTheme() {
  const resolved = appearanceMode === "system"
    ? (schemeMQ.matches ? "light" : "dark") : appearanceMode;
  document.documentElement.dataset.theme = resolved;
  // Redraw visible canvases with updated palette tokens.
  if (currentSection === "overview") {
    cpuSpark.draw();
    gpuSpark.draw();
    netSpark.draw();
  } else if (currentSection === "history" && lastHistoryQuery) {
    renderHistoryCharts();
  } else if (currentSection === "fleet" && fleetData) {
    drawFleetCanvas();
  }
}
schemeMQ.addEventListener?.("change", applyTheme);
listen("theme", (e) => {
  appearanceMode = e.payload || "system";
  applyTheme();
  syncSettingsControls();
});

// --- navigation -------------------------------------------------------------
const SECTION_ORDER = [
  "overview", "history", "processes", "cockpit", "models", "fleet", "system", "settings",
];
let currentSection = "overview";

function showSection(name) {
  if (!SECTION_ORDER.includes(name)) return;
  currentSection = name;
  document.querySelectorAll(".nav-item").forEach((b) =>
    b.classList.toggle("active", b.dataset.section === name));
  document.querySelectorAll(".view").forEach((v) =>
    v.classList.toggle("active", v.id === "view-" + name));
  if (name === "overview") {
    refreshHistory();
    refreshInsights();
    refreshStorageSummary();
    cpuSpark.draw();
    gpuSpark.draw();
    netSpark.draw();
  }
  if (name === "history") refreshMetricHistory();
  if (name === "processes") refreshProcesses();
  if (name === "cockpit") refreshEngines();
  if (name === "models" && !invLoaded) refreshInventory();
  if (name === "fleet") refreshFleet();
  if (name === "system") {
    refreshStorageOverview();
    refreshStartup();
    renderSensorMatrix(lastSample?.temps || []);
  }
  if (name === "settings") refreshSettings();
}

document.querySelectorAll(".nav-item").forEach((b) =>
  b.addEventListener("click", () => showSection(b.dataset.section)));
listen("navigate", (e) => {
  const section = e.payload && e.payload.section;
  if (section) showSection(section);
});

$("pill-ai").addEventListener("click", () => showSection("cockpit"));
$("btn-open-cockpit").addEventListener("click", () => showSection("cockpit"));
$("btn-open-storage").addEventListener("click", () => showSection("system"));
$("license-chip").addEventListener("click", () => showSection("settings"));
$("btn-cmd-trigger").addEventListener("click", () => openPalette());

// --- hardware profile -------------------------------------------------------
let sysProfile = null;
async function loadSystemProfile() {
  try {
    sysProfile = JSON.parse(await invoke("get_system_profile"));
    setText($("top-host"), sysProfile.computer_name || HOST_DEFAULT);
    const coreDesc = sysProfile.perf_cores && sysProfile.eff_cores
      ? `${sysProfile.physical_cores} cores (${sysProfile.perf_cores}P+${sysProfile.eff_cores}E)`
      : `${sysProfile.logical_cores || sysProfile.physical_cores} cores`;
    const ramGb = sysProfile.mem_total_bytes
      ? `${Math.round(sysProfile.mem_total_bytes / GB)} GB`
      : "";
    const osText = sysProfile.os_version && sysProfile.os_version.startsWith("Windows")
      ? sysProfile.os_version
      : `macOS ${sysProfile.os_version}`;
    setText($("top-hw"), `${sysProfile.chip} · ${coreDesc} · ${ramGb} · ${osText}`);
    if (sysProfile.app_version) {
      setText($("about-version"), sysProfile.app_version);
      setText($("brand-ver"), "v" + sysProfile.app_version.split(".").slice(0, 2).join("."));
    }
    if (sysProfile.uptime_seconds) {
      setText($("pill-uptime"), `up ${fmtDuration(sysProfile.uptime_seconds)}`);
    }
  } catch (_) {}
}

// --- upgraded interactive area sparkline ------------------------------------
class Spark {
  constructor(canvas, colorVar, unit, tipEl) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.colorVar = colorVar;
    this.unit = unit || "%";
    this.tipEl = tipEl || null;
    this.buf = [];
    this.max = 100;
    this.autoScale = false;
    this.dirty = false;
    this.sinceDraw = 0;
    this.lastTail = null;
    this.hoverIdx = null;
    if (this.tipEl) {
      this.canvas.addEventListener("mousemove", (e) => this.onMove(e));
      this.canvas.addEventListener("mouseleave", () => {
        this.hoverIdx = null;
        this.tipEl.classList.add("hidden");
        this.draw();
      });
    }
  }
  push(v) {
    if (v === null || v === undefined || Number.isNaN(v)) return;
    this.buf.push(v);
    if (this.buf.length > 120) this.buf.shift();
    this.dirty = true;
    this.sinceDraw++;
  }
  peak() {
    if (!this.buf.length) return null;
    return Math.max(...this.buf);
  }
  needsDraw() {
    if (!this.dirty) return false;
    if (this.lastTail === null || this.sinceDraw >= 3) return true;
    const tail = this.buf[this.buf.length - 1];
    const h = this.canvas.clientHeight || 54;
    const scaleMax = this.autoScale ? Math.max(1, ...this.buf) : this.max;
    return Math.abs(tail - this.lastTail) * ((h - 6) / scaleMax) >= 0.8;
  }
  onMove(e) {
    if (this.buf.length < 2) return;
    const rect = this.canvas.getBoundingClientRect();
    const frac = Math.max(0, Math.min(1, (e.clientX - rect.left) / Math.max(1, rect.width)));
    const n = this.buf.length;
    // buf right-aligned to 120 slots
    const startSlot = 120 - n;
    const slot = Math.round(frac * 119);
    const idx = Math.max(0, Math.min(n - 1, slot - startSlot));
    this.hoverIdx = idx;
    const val = this.buf[idx];
    const secsAgo = n - 1 - idx;
    this.tipEl.textContent = `${val.toFixed(1)}${this.unit} · ${secsAgo === 0 ? "now" : secsAgo + "s ago"}`;
    this.tipEl.classList.remove("hidden");
    this.draw();
  }
  draw() {
    const { canvas, ctx, buf } = this;
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.clientWidth, h = canvas.clientHeight;
    if (w === 0 || h === 0) return;
    const pw = Math.round(w * dpr), ph = Math.round(h * dpr);
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    // Subtle baseline & mid grid
    ctx.strokeStyle = cssVar("--hairline", "rgba(255,255,255,0.06)");
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, h - 1);
    ctx.lineTo(w, h - 1);
    ctx.moveTo(0, Math.round(h * 0.5) + 0.5);
    ctx.lineTo(w, Math.round(h * 0.5) + 0.5);
    ctx.stroke();

    if (buf.length < 2) return;
    const color = cssVar(this.colorVar, "#3ee6c4");
    const max = this.autoScale ? Math.max(1, ...buf) * 1.15 : this.max;
    const n = buf.length;
    const pts = buf.map((v, i) => ({
      x: w - ((n - 1 - i) / 119) * w,
      y: h - 3 - (Math.min(v, max) / max) * (h - 8),
    }));

    // Gradient area fill
    const grad = ctx.createLinearGradient(0, 0, 0, h);
    grad.addColorStop(0, color + "38");
    grad.addColorStop(1, color + "00");
    ctx.beginPath();
    ctx.moveTo(pts[0].x, h - 1);
    for (const p of pts) ctx.lineTo(p.x, p.y);
    ctx.lineTo(pts[pts.length - 1].x, h - 1);
    ctx.closePath();
    ctx.fillStyle = grad;
    ctx.fill();

    // Crisp trace
    ctx.beginPath();
    pts.forEach((p, i) => (i === 0 ? ctx.moveTo(p.x, p.y) : ctx.lineTo(p.x, p.y)));
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.75;
    ctx.lineJoin = "round";
    ctx.stroke();

    // Latest point dot or hover crosshair
    const hi = this.hoverIdx !== null ? pts[this.hoverIdx] : pts[pts.length - 1];
    if (this.hoverIdx !== null) {
      ctx.beginPath();
      ctx.moveTo(hi.x, 0);
      ctx.lineTo(hi.x, h);
      ctx.strokeStyle = color + "77";
      ctx.lineWidth = 1;
      ctx.stroke();
    }
    ctx.beginPath();
    ctx.arc(hi.x, hi.y, 2.8, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();

    this.dirty = false;
    this.lastTail = buf[buf.length - 1];
    this.sinceDraw = 0;
  }
}

class DualSpark {
  constructor(canvas) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.rx = [];
    this.tx = [];
    this.dirty = false;
  }
  push(r, t) {
    this.rx.push(Math.max(0, r || 0));
    this.tx.push(Math.max(0, t || 0));
    if (this.rx.length > 90) { this.rx.shift(); this.tx.shift(); }
    this.dirty = true;
  }
  draw() {
    const { canvas, ctx, rx, tx } = this;
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.clientWidth, h = canvas.clientHeight;
    if (w === 0 || h === 0) return;
    const pw = Math.round(w * dpr), ph = Math.round(h * dpr);
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    ctx.strokeStyle = cssVar("--hairline", "rgba(255,255,255,0.06)");
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, h - 1);
    ctx.lineTo(w, h - 1);
    ctx.stroke();
    if (rx.length < 2) return;
    const max = Math.max(1024, ...rx, ...tx) * 1.15;
    const drawLine = (arr, color) => {
      const n = arr.length;
      ctx.beginPath();
      arr.forEach((v, i) => {
        const x = w - ((n - 1 - i) / 89) * w;
        const y = h - 3 - (Math.min(v, max) / max) * (h - 7);
        if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      });
      ctx.strokeStyle = color;
      ctx.lineWidth = 1.5;
      ctx.stroke();
    };
    drawLine(rx, cssVar("--pa", "#3ee6c4"));
    drawLine(tx, cssVar("--sky", "#38bdf8"));
    this.dirty = false;
  }
}

const cpuSpark = new Spark($("cpu-spark"), "--pa", "%", $("cpu-spark-tip"));
const gpuSpark = new Spark($("gpu-spark"), "--violet", "%", $("gpu-spark-tip"));
const netSpark = new DualSpark($("net-spark"));

let lastDraw = 0;
let pendingSample = null;
let frameCount = 0;
function rafLoop(ts) {
  if (!uiHidden && pendingSample && ts - lastDraw >= 950) {
    applySample(pendingSample);
    pendingSample = null;
    frameCount++;
    if (currentSection === "overview") {
      if (frameCount % 2 === 0 || frameCount <= 3) {
        if (cpuSpark.needsDraw()) cpuSpark.draw();
        if (gpuSpark.needsDraw()) gpuSpark.draw();
        if (netSpark.dirty) netSpark.draw();
      }
    }
    lastDraw = ts;
  }
  requestAnimationFrame(rafLoop);
}
requestAnimationFrame(rafLoop);

// --- telemetry application --------------------------------------------------
let firstSample = true;
let lastSample = null;
function finishCollecting() {
  if (!firstSample) return;
  firstSample = false;
  document.querySelectorAll("[data-collecting]").forEach((el) => {
    el.classList.add("done");
    el.querySelectorAll("img").forEach(disarmLoader);
  });
}

function pillClassForThermal(label) {
  if (!label || label === "Nominal") return "ok";
  if (label === "Fair") return "warm";
  return "hot";
}
function pillClassForPressure(label) {
  if (!label || label === "Normal") return "ok";
  if (label === "Warning") return "warm";
  return "hot";
}
function tempColor(c) {
  if (c < 58) return "var(--pa)";
  if (c < 78) return "var(--warm)";
  return "var(--danger)";
}

let lastMiniSensorKey = "";
function renderMiniSensors(temps) {
  if (!Array.isArray(temps) || !temps.length) return;
  const top4 = temps.slice(0, 4);
  const key = top4.map((s) => `${s.name}:${s.c.toFixed(0)}`).join("|");
  if (key === lastMiniSensorKey) return;
  lastMiniSensorKey = key;
  $("mini-sensors").innerHTML = top4.map((s) => {
    const pct = Math.max(4, Math.min(100, ((s.c - 20) / 85) * 100));
    const shortName = s.name.replace(/^PMU\s*/i, "");
    return `<div class="mini-sensor-row">` +
      `<span class="ms-name" title="${esc(s.name)}">${esc(shortName)}</span>` +
      `<span class="ms-track"><span class="ms-fill" style="display:block;width:${pct.toFixed(0)}%;background:${tempColor(s.c)}"></span></span>` +
      `<span class="ms-val">${s.c.toFixed(0)}°C</span></div>`;
  }).join("");
}

function renderSensorMatrix(temps) {
  const host = $("sensor-matrix");
  if (!host) return;
  if (!Array.isArray(temps) || !temps.length) {
    host.innerHTML = `<div class="muted">No die temperature sensors reported yet.</div>`;
    return;
  }
  setText($("sensor-matrix-meta"), `${temps.length} active IOHID die sensors`);
  host.innerHTML = temps.map((s) => {
    const pct = Math.max(4, Math.min(100, ((s.c - 20) / 85) * 100));
    return `<div class="sensor-cell">` +
      `<div class="sensor-cell-top"><span class="s-nm">${esc(s.name)}</span><span class="s-val">${s.c.toFixed(1)}°C</span></div>` +
      `<div class="s-track"><div class="s-fill" style="width:${pct.toFixed(0)}%;background:${tempColor(s.c)}"></div></div></div>`;
  }).join("");
}

let lastRailKey = "";
function renderPowerRails(s) {
  const rails = [];
  if (s.gpu_w !== null && s.gpu_w !== undefined) rails.push(["GPU", `${fmt(s.gpu_w, 1)}W`]);
  if (s.cpu_w !== null && s.cpu_w !== undefined) rails.push(["CPU", `${fmt(s.cpu_w, 1)}W`]);
  if (s.dram_w !== null && s.dram_w !== undefined) rails.push(["DRAM", `${fmt(s.dram_w, 1)}W`]);
  if (s.ane_w !== null && s.ane_w !== undefined) rails.push(["ANE", `${fmt(s.ane_w, 1)}W`]);
  const key = rails.map((r) => r.join("=")).join("|");
  if (key === lastRailKey) return;
  lastRailKey = key;
  $("power-rails").innerHTML = rails.map(([k, v]) =>
    `<span class="rail-chip">${k} <b>${v}</b></span>`).join("");
}

function applySample(s) {
  lastSample = s;
  finishCollecting();

  // CPU
  setText($("cpu-val"), fmt(s.cpu_util, 1));
  cpuSpark.push(s.cpu_util);
  const cPeak = cpuSpark.peak();
  if (cPeak !== null) setText($("cpu-peak"), `peak ${cPeak.toFixed(0)}%`);
  if (s.load_1 !== undefined && (s.load_1 > 0 || s.load_5 > 0 || s.load_15 > 0)) {
    setText($("cpu-load"), `load ${fmt(s.load_1, 2)} · ${fmt(s.load_5, 2)} · ${fmt(s.load_15, 2)}`);
  } else if (sysProfile?.logical_cores) {
    setText($("cpu-load"), `${sysProfile.logical_cores} logical cores`);
  }

  // GPU
  setText($("gpu-val"), fmt(s.gpu_util, 1));
  gpuSpark.push(s.gpu_util);
  const gPeak = gpuSpark.peak();
  if (gPeak !== null) setText($("gpu-peak"), `peak ${gPeak.toFixed(0)}%`);
  setText($("gpu-w"), s.gpu_w === null || s.gpu_w === undefined ? "— W" : `${fmt(s.gpu_w, 2)} W`);

  // Memory + Segmented breakdown
  if (s.mem_total) {
    const total = s.mem_total;
    setText($("mem-val"), fmt(s.mem_used / GB, 1));
    setText($("mem-sub"), `of ${fmt(total / GB, 0)} GB (${fmt(s.mem_pct, 0)}%)`);
    const act = s.mem_active || 0;
    const wire = s.mem_wired || 0;
    const cmp = s.mem_compressed || 0;
    setText($("mem-act-val"), fmtBytes(act));
    setText($("mem-wire-val"), fmtBytes(wire));
    setText($("mem-cmp-val"), fmtBytes(cmp));
    $("mem-seg-active").style.width = `${Math.min(100, (act / total) * 100).toFixed(2)}%`;
    $("mem-seg-wired").style.width = `${Math.min(100, (wire / total) * 100).toFixed(2)}%`;
    $("mem-seg-comp").style.width = `${Math.min(100, (cmp / total) * 100).toFixed(2)}%`;
  }
  const pLabel = s.pressure_label || "Normal";
  const pCls = pillClassForPressure(pLabel);
  const pBadge = $("mem-pressure-badge");
  setText(pBadge, pLabel);
  pBadge.className = `badge-pill ${pCls}`;
  const pTop = $("pill-pressure");
  setText(pTop, `Mem: ${pLabel}`);
  pTop.className = `status-pill ${pCls}`;
  setText($("swap-sub"), s.swap_used > 0 ? `swap ${fmtBytes(s.swap_used)}` : "swap 0");

  // Thermals & Power
  if (s.temp_max !== null && s.temp_max !== undefined) {
    setText($("temp-val"), fmt(s.temp_max, 1));
    setText($("temp-sub"), `${s.temp_name || "die"} · ${s.temp_count || 0} sensors`);
  }
  const tLabel = s.thermal_label || "Nominal";
  const tCls = pillClassForThermal(tLabel);
  const tBadge = $("thermal-badge");
  setText(tBadge, tLabel);
  tBadge.className = `badge-pill ${tCls}`;
  const tTop = $("pill-thermal");
  setText(tTop, `Thermal: ${tLabel}`);
  tTop.className = `status-pill ${tCls}`;
  if (Array.isArray(s.temps)) {
    renderMiniSensors(s.temps);
    if (currentSection === "system") renderSensorMatrix(s.temps);
  }
  renderPowerRails(s);

  // Network I/O
  if (s.net_rx_bps !== undefined) {
    setText($("net-rx"), fmtRate(s.net_rx_bps));
    setText($("net-tx"), fmtRate(s.net_tx_bps));
    setText($("net-iface"), s.net_iface ? `interface ${s.net_iface}` : "physical NIC");
    setText($("net-totals"), `total ↓ ${fmtBytes(s.net_total_rx)} · ↑ ${fmtBytes(s.net_total_tx)}`);
    netSpark.push(s.net_rx_bps, s.net_tx_bps);
  }

  // Uptime
  if (s.uptime_s) {
    setText($("pill-uptime"), `up ${fmtDuration(s.uptime_s)}`);
  }
}

listen("telemetry", (e) => { finishCollecting(); pendingSample = e.payload; });
listen("telemetry-backlog", (e) => {
  const arr = Array.isArray(e.payload) ? e.payload : [];
  let latest = null;
  for (const s of arr) {
    cpuSpark.push(s.cpu_util);
    gpuSpark.push(s.gpu_util);
    if (s.net_rx_bps !== undefined) netSpark.push(s.net_rx_bps, s.net_tx_bps);
    if (!latest || s.timestamp >= latest.timestamp) latest = s;
  }
  if (latest) pendingSample = latest;
});
document.addEventListener("visibilitychange", () => {
  invoke("set_presentation", { hidden: document.hidden }).catch(() => {});
  if (document.hidden) {
    document.querySelectorAll("img[data-src]").forEach(disarmLoader);
  } else {
    document.querySelectorAll("[data-collecting]:not(.done) img, #ai-scan-loader:not(.hidden)").forEach(armLoader);
  }
});
listen("presentation", (e) => { uiHidden = !!e.payload; });

// --- insights ---------------------------------------------------------------
function renderInsights(list) {
  const host = $("insights");
  if (!Array.isArray(list) || list.length === 0) {
    if (host.innerHTML !== "") host.innerHTML = "";
    return;
  }
  host.innerHTML = list.map((i) => {
    let cta = "";
    if (i.id && i.id.startsWith("idle-model-")) {
      cta = `<button class="btn small" data-insight-nav="cockpit" type="button">Manage in Cockpit</button>`;
    } else if (i.id === "sustained-cpu" || i.id === "swap-pressure") {
      cta = `<button class="btn small" data-insight-nav="processes" type="button">Inspect Processes</button>`;
    }
    return `<div class="insight ${i.is_warning ? "warning" : ""}">` +
      `<span class="i-title">${esc(i.title)}</span>` +
      `<span class="i-window">${esc(i.window_text)}</span>` +
      `<span class="i-right">${cta}<span class="i-prov">${esc(i.provenance)}</span></span></div>`;
  }).join("");
  host.querySelectorAll("[data-insight-nav]").forEach((btn) =>
    btn.addEventListener("click", () => showSection(btn.dataset.insightNav)));
}
listen("insights", (e) => renderInsights(e.payload));
async function refreshInsights() {
  try { renderInsights(JSON.parse(await invoke("get_insights"))); } catch (_) {}
}

// --- recent events ----------------------------------------------------------
let lastHistoryRaw = "";
let lastHistoryRender = 0;
async function refreshHistory() {
  try {
    const raw = await invoke("get_history");
    const nowMs = Date.now();
    if (raw === lastHistoryRaw && nowMs - lastHistoryRender < 60000) return;
    lastHistoryRaw = raw;
    lastHistoryRender = nowMs;
    const data = JSON.parse(raw);
    const items = [];
    for (const e of (data.events || [])) {
      items.push({ kind: e.kind, text: e.summary, when: Date.parse(e.timestamp) / 1000 });
    }
    for (const e of (data.log || [])) {
      items.push({ kind: e.kind, text: e.text, when: e.timestamp });
    }
    items.sort((a, b) => b.when - a.when);
    const top = items.slice(0, 16);
    $("events-list").innerHTML = top.length
      ? top.map((e) => {
          const cls = e.kind === "alert" ? "k-alert"
            : e.kind.includes("thermal") ? "k-thermal"
            : e.kind === "process" ? "k-process" : "";
          return `<li><span class="e-kind ${cls}">${esc(e.kind)}</span><span>${esc(e.text)}</span>` +
            `<span class="e-when">${relTime(e.when)}</span></li>`;
        }).join("")
      : `<li class="muted">No events recorded yet.</li>`;
  } catch (_) {}
}
setInterval(() => {
  if (!uiHidden && currentSection === "overview") { refreshHistory(); refreshInsights(); }
}, 10000);

// --- History & Trends (SQLite tiered rollups) -------------------------------
let historyRange = "1h";
let lastHistoryQuery = null;

const HISTORY_CHARTS = [
  { id: "cpu", metric: "cpu_util", colorVar: "--pa", unit: "%", maxFixed: 100, scale: 1, digits: 1 },
  { id: "gpu", metric: "gpu_util", colorVar: "--violet", unit: "%", maxFixed: 100, scale: 1, digits: 1 },
  { id: "mem", metric: "mem_used", colorVar: "--sky", unit: " GB", maxFixed: null, scale: 1 / GB, digits: 2 },
  { id: "gpuw", metric: "gpu_w", colorVar: "--amber", unit: " W", maxFixed: null, scale: 1, digits: 2 },
  { id: "temp", metric: "temp_max", colorVar: "--danger", unit: "°C", maxFixed: 105, scale: 1, digits: 1 },
];

async function refreshMetricHistory() {
  try {
    lastHistoryQuery = JSON.parse(await invoke("get_metric_history", { range: historyRange }));
    const mins = Math.round((lastHistoryQuery.bucket_seconds || 60) / 60);
    setText($("history-meta"), mins >= 60 ? `${mins / 60}h buckets` : `${mins}m buckets`);
    renderHistoryCharts();
  } catch (_) {}
}

function drawHistoryChart(cfg, series, hoverX) {
  const cv = $("hchart-" + cfg.id);
  const statEl = $("hstat-" + cfg.id);
  const tipEl = $("htip-" + cfg.id);
  if (!cv) return;

  const dpr = window.devicePixelRatio || 1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if (w === 0 || h === 0) return;
  const pw = Math.round(w * dpr), ph = Math.round(h * dpr);
  if (cv.width !== pw || cv.height !== ph) {
    cv.width = pw;
    cv.height = ph;
  }
  const ctx = cv.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);

  const pts = (series && series.points) || [];
  const muted = cssVar("--muted", "#94a0b2");
  const hairline = cssVar("--hairline", "rgba(255,255,255,0.06)");

  if (!pts.length) {
    setText(statEl, "no data in window");
    ctx.fillStyle = muted;
    ctx.font = "12px -apple-system, sans-serif";
    ctx.textAlign = "center";
    ctx.fillText("Collecting buckets for this metric — data appears every minute.", w / 2, h / 2);
    return;
  }

  const sc = cfg.scale;
  statEl.innerHTML =
    `<span>Avg <b>${(series.avg * sc).toFixed(cfg.digits)}${cfg.unit}</b></span>` +
    `<span>Peak <b>${(series.max * sc).toFixed(cfg.digits)}${cfg.unit}</b></span>` +
    `<span>Min <b>${(series.min * sc).toFixed(cfg.digits)}${cfg.unit}</b></span>`;

  const padL = 42, padR = 12, padT = 12, padB = 24;
  const plotW = Math.max(10, w - padL - padR);
  const plotH = Math.max(10, h - padT - padB);

  let yMax = cfg.maxFixed;
  if (!yMax) {
    if (cfg.metric === "mem_used" && sysProfile?.mem_total_bytes) {
      yMax = sysProfile.mem_total_bytes / GB;
    } else {
      yMax = Math.max(1, series.max * sc * 1.15);
    }
  }
  const yMin = 0;

  const tMin = pts[0].ts;
  const tMax = Math.max(tMin + 1, pts[pts.length - 1].ts);
  const xOf = (ts) => pts.length === 1 ? padL + plotW / 2 : padL + ((ts - tMin) / (tMax - tMin)) * plotW;
  const yOf = (val) => padT + plotH - (Math.max(yMin, Math.min(yMax, val)) - yMin) / (yMax - yMin) * plotH;

  // Horizontal grid + Y labels
  ctx.strokeStyle = hairline;
  ctx.lineWidth = 1;
  ctx.fillStyle = muted;
  ctx.font = "10.5px -apple-system, sans-serif";
  ctx.textAlign = "right";
  for (let i = 0; i <= 3; i++) {
    const frac = i / 3;
    const y = Math.round(padT + plotH * (1 - frac)) + 0.5;
    const v = yMin + (yMax - yMin) * frac;
    ctx.beginPath();
    ctx.moveTo(padL, y);
    ctx.lineTo(w - padR, y);
    ctx.stroke();
    ctx.fillText(v >= 10 ? v.toFixed(0) : v.toFixed(1), padL - 6, y + 3);
  }

  // X axis labels
  const longRange = historyRange === "7d" || historyRange === "30d";
  ctx.textAlign = "center";
  const xTicks = Math.min(4, pts.length);
  for (let i = 0; i < xTicks; i++) {
    const idx = xTicks === 1 ? 0 : Math.round((i / (xTicks - 1)) * (pts.length - 1));
    const p = pts[idx];
    ctx.fillText(fmtClock(p.ts, longRange), xOf(p.ts), h - 6);
  }

  const color = cssVar(cfg.colorVar, "#3ee6c4");

  // Min-max shaded band
  if (pts.length >= 2) {
    ctx.beginPath();
    pts.forEach((p, i) => {
      const x = xOf(p.ts), y = yOf(p.max * sc);
      if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
    });
    for (let i = pts.length - 1; i >= 0; i--) {
      ctx.lineTo(xOf(pts[i].ts), yOf(pts[i].min * sc));
    }
    ctx.closePath();
    ctx.fillStyle = color + "24";
    ctx.fill();

    // Avg line
    ctx.beginPath();
    pts.forEach((p, i) => {
      const x = xOf(p.ts), y = yOf(p.avg * sc);
      if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
    });
    ctx.strokeStyle = color;
    ctx.lineWidth = 2;
    ctx.lineJoin = "round";
    ctx.stroke();
  } else {
    const p = pts[0];
    ctx.beginPath();
    ctx.arc(xOf(p.ts), yOf(p.avg * sc), 4, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
  }

  // Hover crosshair
  if (hoverX !== null && hoverX !== undefined) {
    let best = 0, bestDist = Infinity;
    for (let i = 0; i < pts.length; i++) {
      const d = Math.abs(xOf(pts[i].ts) - hoverX);
      if (d < bestDist) { bestDist = d; best = i; }
    }
    const p = pts[best];
    const px = xOf(p.ts), py = yOf(p.avg * sc);
    ctx.beginPath();
    ctx.moveTo(px, padT);
    ctx.lineTo(px, padT + plotH);
    ctx.strokeStyle = color + "88";
    ctx.lineWidth = 1;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(px, py, 3.8, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();

    tipEl.innerHTML =
      `<strong>${fmtClock(p.ts, true)}</strong> · ` +
      `Avg <b>${(p.avg * sc).toFixed(cfg.digits)}${cfg.unit}</b> ` +
      `<span class="muted">(min ${(p.min * sc).toFixed(cfg.digits)} · max ${(p.max * sc).toFixed(cfg.digits)} · n=${p.count})</span>`;
    tipEl.classList.remove("hidden");
  }
}

function renderHistoryCharts() {
  if (!lastHistoryQuery) return;
  const map = lastHistoryQuery.series || {};
  for (const cfg of HISTORY_CHARTS) {
    drawHistoryChart(cfg, map[cfg.metric], null);
  }
}

for (const cfg of HISTORY_CHARTS) {
  const cv = $("hchart-" + cfg.id);
  const tip = $("htip-" + cfg.id);
  cv.addEventListener("mousemove", (e) => {
    if (!lastHistoryQuery) return;
    const rect = cv.getBoundingClientRect();
    drawHistoryChart(cfg, (lastHistoryQuery.series || {})[cfg.metric], e.clientX - rect.left);
  });
  cv.addEventListener("mouseleave", () => {
    tip.classList.add("hidden");
    if (lastHistoryQuery) drawHistoryChart(cfg, (lastHistoryQuery.series || {})[cfg.metric], null);
  });
}

document.querySelectorAll("#history-range .seg-btn").forEach((b) =>
  b.addEventListener("click", () => {
    historyRange = b.dataset.range;
    document.querySelectorAll("#history-range .seg-btn").forEach((x) =>
      x.classList.toggle("active", x === b));
    refreshMetricHistory();
  }));
$("btn-history-refresh").addEventListener("click", refreshMetricHistory);

// --- Local AI Engines & AI Cockpit ------------------------------------------
let lastEnginesKey = "";
let lastEngines = [];
const benchResults = new Map(); // model -> { ok, text }
const benchBusy = new Set();

function engineTps(e) {
  return e.throughput && e.throughput.tokens_per_second !== null &&
    e.throughput.tokens_per_second !== undefined
    ? e.throughput.tokens_per_second : null;
}

function updateEnginesUI(engines, forceRender) {
  lastEngines = engines;
  const onlineCount = engines.filter((e) => e.online).length;
  const loadedCount = engines.reduce((a, e) => a + (e.online ? (e.loaded_models || []).length : 0), 0);

  setText($("nav-ai-count"), onlineCount > 0 ? String(onlineCount) : "");
  const aiPill = $("pill-ai");
  setText(aiPill, onlineCount > 0
    ? `AI: ${onlineCount} online · ${loadedCount} loaded`
    : "AI: offline");
  aiPill.className = `status-pill interactive ${onlineCount > 0 ? "pa" : ""}`;

  const key = engines.map((e) => [
    e.kind, e.online, e.version || "",
    (e.loaded_models || []).map((m) => `${m.name}:${m.memory_bytes || 0}:${m.kv_cache_usage_ratio || ""}`).join(","),
    engineTps(e) !== null ? engineTps(e).toFixed(1) : "",
    e.requests_in_flight || 0,
  ].join("|")).join(";");
  if (forceRender || key !== lastEnginesKey) {
    lastEnginesKey = key;
    renderEngineStrip(engines);
    renderCockpit(engines);
  }
}

async function refreshEngines() {
  try {
    const engines = JSON.parse(await invoke("get_engines"));
    updateEnginesUI(engines, false);
    $("ai-scan-loader").classList.add("hidden");
    disarmLoader($("ai-scan-loader"));
  } catch (_) {}
}

$("btn-cockpit-refresh").addEventListener("click", async () => {
  toast("Probing local AI engines…");
  try {
    const engines = JSON.parse(await invoke("force_refresh_engines"));
    updateEnginesUI(engines, true);
    toast("AI engines refreshed.");
  } catch (e) {
    toast("Engine probe failed: " + e);
  }
});

function renderEngineStrip(engines) {
  const host = $("engines");
  host.innerHTML = "";
  for (const e of engines) {
    const row = document.createElement("div");
    row.className = "engine";
    const models = (e.loaded_models || []).map((m) =>
      `${m.name}${m.quantization ? " · " + m.quantization : ""}`).join(", ");
    const tps = engineTps(e);
    const inFlight = e.requests_in_flight && e.requests_in_flight > 0;
    const lat = e.online && e.latency_ms ? ` · ${e.latency_ms.toFixed(0)}ms` : "";
    row.innerHTML =
      `<span class="dot ${e.online ? "on" : ""}"></span>` +
      `<span class="kind">${esc(engineName(e.kind))}</span>` +
      `<span class="detail">${e.online
        ? esc((models || "online · idle") + (e.version ? ` · v${e.version}` : "") + lat)
        : esc(e.error || "offline")}</span>` +
      `<span class="tps">${inFlight ? '<img src="loaders/pulse-generating.svg" alt="generating">' : ""}${tps !== null ? tps.toFixed(1) + " tok/s" : ""}</span>`;
    row.addEventListener("click", () => showSection("cockpit"));
    host.appendChild(row);
  }
}

function renderCockpit(engines) {
  // Unified AI Memory Budget
  const totalRam = sysProfile?.mem_total_bytes || lastSample?.mem_total || 0;
  let aiBytes = 0;
  let loadedModels = 0;
  let onlineEngines = 0;
  for (const e of engines) {
    if (!e.online) continue;
    onlineEngines++;
    for (const m of (e.loaded_models || [])) {
      loadedModels++;
      if (m.memory_bytes) aiBytes += m.memory_bytes;
    }
  }
  const aiPct = totalRam > 0 ? Math.min(100, (aiBytes / totalRam) * 100) : 0;
  setText($("ai-budget-summary"),
    aiBytes > 0
      ? `${fmtBytes(aiBytes)} held by models (${aiPct.toFixed(1)}% of ${fmtBytes(totalRam)})`
      : `${onlineEngines} of ${engines.length} engines online · ${loadedModels} models loaded`);
  const bBar = $("ai-budget-bar");
  bBar.style.width = `${aiPct.toFixed(1)}%`;
  bBar.className = aiPct > 75 ? "hot" : aiPct > 50 ? "warm" : "";
  $("ai-budget-foot").innerHTML =
    `<span>${onlineEngines} engines online · ${loadedModels} models active in unified memory</span>` +
    `<span>Loopback only (127.0.0.1)</span>`;

  const host = $("cockpit");
  host.innerHTML = "";
  for (const e of engines) {
    const card = document.createElement("div");
    card.className = "cockpit-card";
    const tps = engineTps(e);
    const inFlight = e.requests_in_flight && e.requests_in_flight > 0;
    const latPill = e.online && e.latency_ms
      ? `<span class="badge-pill">${e.latency_ms.toFixed(0)} ms</span>` : "";
    const statusPill = e.online
      ? `<span class="badge-pill pa">Online</span>`
      : `<span class="badge-pill">Offline</span>`;

    const head =
      `<span class="status-dot ${e.online ? "on" : ""}"></span>` +
      `<span class="kind">${esc(engineName(e.kind))}</span>` +
      statusPill + latPill +
      `<span class="endpoint">${esc(e.host)}:${e.port}${e.version ? " · v" + esc(e.version) : ""}</span>` +
      `<span class="tps">${inFlight ? '<img src="loaders/pulse-generating.svg" alt="generating">' : ""}${tps !== null ? tps.toFixed(1) + " tok/s" : ""}</span>`;

    let body = "";
    if (!e.online) {
      body = `<div class="muted">${esc(e.error || "Not running on loopback.")}</div>`;
    } else if (!e.loaded_models || e.loaded_models.length === 0) {
      body = `<div class="muted">Engine online — no model currently loaded in memory.</div>`;
    } else {
      body = `<div class="model-rows">` + e.loaded_models.map((m) => {
        const pills = [];
        if (m.parameter_size) pills.push(`<span class="badge-pill violet">${esc(m.parameter_size)}</span>`);
        if (m.quantization) pills.push(`<span class="badge-pill">${esc(m.quantization)}</span>`);
        if (m.memory_bytes) pills.push(`<span>${fmtBytes(m.memory_bytes)} VRAM</span>`);
        if (m.context_length) pills.push(`<span>ctx ${m.context_length.toLocaleString()}</span>`);
        if (m.kv_cache_usage_ratio !== null && m.kv_cache_usage_ratio !== undefined) {
          pills.push(`<span>KV ${Math.round(m.kv_cache_usage_ratio * 100)}%</span>`);
        }
        const actions = e.kind === "ollama"
          ? `<div class="m-actions">` +
            `<button class="btn small" data-bench="${esc(m.name)}" ${benchBusy.has(m.name) ? "disabled" : ""} type="button">${benchBusy.has(m.name) ? "Measuring…" : "Benchmark tok/s"}</button>` +
            `<button class="btn danger-soft small" data-unload="${esc(m.name)}" type="button">Unload</button></div>`
          : "";
        const br = benchResults.get(m.name);
        const benchHtml = br
          ? `<div class="bench-result ${br.ok ? "" : "err"}">${esc(br.text)}</div>` : "";
        return `<div class="model-row">` +
          `<div class="model-row-top"><span class="m-name">${esc(m.name)}</span>${actions}</div>` +
          `<div class="m-meta">${pills.join(" ")}</div>${benchHtml}</div>`;
      }).join("") + `</div>`;
    }
    const inflight = e.online && (e.requests_in_flight || e.requests_queued)
      ? `<div class="muted">${e.requests_in_flight || 0} in flight · ${e.requests_queued || 0} queued</div>` : "";
    const note = e.throughput && e.throughput.method_note
      ? `<div class="cockpit-note">${esc(e.throughput.method_note)}</div>` : "";

    card.innerHTML = `<div class="cockpit-head">${head}</div>${body}${inflight}${note}`;
    card.querySelectorAll("[data-bench]").forEach((btn) =>
      btn.addEventListener("click", () => runOllamaBenchmark(btn.dataset.bench)));
    card.querySelectorAll("[data-unload]").forEach((btn) =>
      btn.addEventListener("click", () => runOllamaUnload(btn.dataset.unload)));
    host.appendChild(card);
  }
}

async function runOllamaBenchmark(model) {
  if (benchBusy.has(model)) return;
  benchBusy.add(model);
  benchResults.set(model, { ok: true, text: "Running 48-token live measurement…" });
  renderCockpit(lastEngines);
  try {
    const res = JSON.parse(await invoke("benchmark_ollama", { model }));
    const streamed = res.streamed_tps ? ` · streamed ${res.streamed_tps.toFixed(1)} tok/s` : "";
    benchResults.set(model, {
      ok: true,
      text: `Measured: ${res.ground_truth_tps.toFixed(1)} tok/s · TTFT ${res.first_token_latency_s.toFixed(2)}s · ${res.eval_count} tokens${streamed}`,
    });
    toast(`${model}: ${res.ground_truth_tps.toFixed(1)} tok/s`);
  } catch (err) {
    benchResults.set(model, { ok: false, text: `Benchmark failed: ${err}` });
  } finally {
    benchBusy.delete(model);
    renderCockpit(lastEngines);
  }
}

async function runOllamaUnload(model) {
  const ok = await showModal({
    title: `Unload ${model}?`,
    body: `Pulse will send keep_alive: 0 to Ollama on 127.0.0.1 so ${model} releases its unified memory immediately. The model stays on disk.`,
    confirmLabel: "Unload Model",
  });
  if (!ok) return;
  try {
    const engines = JSON.parse(await invoke("unload_ollama_model", { model }));
    updateEnginesUI(engines, true);
    toast(`Unloaded ${model} — memory released.`);
  } catch (err) {
    toast(`Unload failed: ${err}`);
  }
}

refreshEngines();
setInterval(() => {
  if (!uiHidden && (currentSection === "overview" || currentSection === "cockpit")) refreshEngines();
}, 5000);

// --- Model Library ----------------------------------------------------------
let invData = null;
let invLoaded = false;
let invSource = "all";
let invSort = "size-desc";
let invQuery = "";

const SRC_COLORS = {
  ollama: "var(--pa)",
  lmstudio: "var(--violet)",
  huggingface: "var(--amber)",
  mlx: "var(--sky)",
  "loose-gguf": "var(--faint)",
};

async function refreshInventory() {
  armLoader($("inv-loader"));
  $("inv-loader").classList.remove("hidden");
  try {
    invData = JSON.parse(await invoke("get_inventory"));
    invLoaded = true;
    renderInventory();
  } catch (_) {} finally {
    $("inv-loader").classList.add("hidden");
    disarmLoader($("inv-loader"));
  }
}

function renderInventory() {
  if (!invData) return;
  const all = invData.entries || [];
  const totalBytes = all.reduce((a, e) => a + e.size_bytes, 0);
  setText($("inv-summary"), `${all.length} models · ${fmtBytes(totalBytes)} on disk`);

  // Breakdown by source
  const bySrc = new Map();
  for (const e of all) bySrc.set(e.source, (bySrc.get(e.source) || 0) + e.size_bytes);
  const bar = $("inv-breakdown-bar");
  const leg = $("inv-legend");
  if (totalBytes > 0) {
    const sortedSrc = [...bySrc.entries()].sort((a, b) => b[1] - a[1]);
    bar.innerHTML = sortedSrc.map(([src, sz]) =>
      `<div class="seg" style="width:${((sz / totalBytes) * 100).toFixed(2)}%;background:${SRC_COLORS[src] || "var(--pa)"}"></div>`
    ).join("");
    leg.innerHTML = sortedSrc.map(([src, sz]) =>
      `<span><i style="background:${SRC_COLORS[src] || "var(--pa)"}"></i>${esc(src)} <b>${fmtBytes(sz)}</b></span>`
    ).join("");
  } else {
    bar.innerHTML = "";
    leg.innerHTML = `<span class="muted">No local model stores found yet.</span>`;
  }

  // Orphan blob detector
  const orphan = invData.ollama ? invData.ollama.orphan_blob_bytes : 0;
  const ob = $("inv-orphan-banner");
  if (orphan > 10 * MB) {
    ob.textContent = `Heads up: Ollama has ${fmtBytes(orphan)} of unreferenced orphan blobs in ~/.ollama/models/blobs.`;
    ob.classList.remove("hidden");
  } else {
    ob.classList.add("hidden");
  }

  // Filter & sort
  const q = invQuery.toLowerCase();
  const filtered = all.filter((e) => {
    if (invSource !== "all" && e.source !== invSource) return false;
    if (q && !(e.name.toLowerCase().includes(q) || (e.detail || "").toLowerCase().includes(q))) return false;
    return true;
  });
  filtered.sort((a, b) => {
    if (invSort === "size-asc") return a.size_bytes - b.size_bytes;
    if (invSort === "name") return a.name.localeCompare(b.name);
    return b.size_bytes - a.size_bytes;
  });

  const list = $("inv-list");
  if (!filtered.length) {
    list.innerHTML = `<li class="muted">No models match this filter.</li>`;
    return;
  }
  list.innerHTML = filtered.map((e) =>
    `<li>` +
    `<span class="src s-${esc(e.source)}">${esc(e.source)}</span>` +
    `<span class="nm" title="${esc(e.path)}">${esc(e.name)}</span>` +
    (e.detail ? `<span class="quant">${esc(e.detail)}</span>` : "") +
    `<span class="sz">${fmtBytes(e.size_bytes)}</span>` +
    `<button class="btn ghost small" data-reveal="${esc(e.path)}" type="button" title="Reveal in Finder">Reveal</button>` +
    `</li>`
  ).join("");
  list.querySelectorAll("[data-reveal]").forEach((btn) =>
    btn.addEventListener("click", () => revealPath(btn.dataset.reveal)));
}

$("btn-inv-refresh").addEventListener("click", refreshInventory);
document.querySelectorAll("#inv-tabs .tab").forEach((t) =>
  t.addEventListener("click", () => {
    invSource = t.dataset.src;
    document.querySelectorAll("#inv-tabs .tab").forEach((x) => x.classList.toggle("active", x === t));
    renderInventory();
  }));
$("inv-sort").addEventListener("change", (e) => { invSort = e.target.value; renderInventory(); });
$("inv-search").addEventListener("input", (e) => { invQuery = e.target.value.trim(); renderInventory(); });

// --- Processes --------------------------------------------------------------
let procTab = "all";
let procSort = "cpu";
let procGrouped = true;
let procQuery = "";
let procList = [];
let procRevision = 0;
let renderedPids = [];
let selectedPid = null;
let focusPid = null;
let ownUser = null;
const sparkHist = new Map();

const AI_RE = /(ollama|llama|lm[\s_-]?studio|mlx|python|vllm|whisper|comfy|stable.?diffusion|pytorch|coreml|ane|huggingface|kobold)/i;
const isAppProcess = (p) => !!(p.path && p.path.includes(".app/"));
const isAiProcess = (p) => AI_RE.test(p.name || "") || AI_RE.test(p.path || "");

function groupName(p) {
  if (p.path && p.path.includes(".app/")) {
    const idx = p.path.indexOf(".app/");
    const before = p.path.slice(0, idx);
    return before.split("/").pop() || p.name;
  }
  return p.name;
}
function healthClass(cpuFrac) {
  if (cpuFrac < 0.6) return "calm";
  if (cpuFrac < 0.85) return "warm";
  return "hot";
}

async function refreshProcesses() {
  try {
    procList = JSON.parse(await invoke("get_processes"));
    procRevision++;
    setText($("nav-proc-count"), String(procList.length));
  } catch (_) { return; }
  if (!ownUser) {
    const self = procList.find((p) => p.name === "pulse-app");
    if (self) ownUser = self.user;
  }
  for (const p of procList) {
    let h = sparkHist.get(p.pid);
    if (!h) { h = []; sparkHist.set(p.pid, h); }
    h.push(p.cpu_percent);
    if (h.length > 30) h.shift();
  }
  if (sparkHist.size > 4000) {
    const alive = new Set(procList.map((p) => p.pid));
    for (const pid of sparkHist.keys()) if (!alive.has(pid)) sparkHist.delete(pid);
  }
  renderProcesses();
  if (focusPid !== null) {
    const p = procList.find((x) => x.pid === focusPid);
    focusPid = null;
    if (p) selectProcess(p.pid, true);
  }
  if (selectedPid !== null && !procList.some((p) => p.pid === selectedPid)) {
    selectedPid = null;
    $("inspector").innerHTML = `<div class="muted pad">That process has exited. Select another process to inspect it.</div>`;
  }
}

function partitionProcesses() {
  const q = procQuery.toLowerCase();
  let apps = 0, ai = 0;
  const list = [];
  for (const p of procList) {
    const isApp = isAppProcess(p);
    const isAi = isAiProcess(p);
    if (isApp) apps++;
    if (isAi) ai++;
    if (procTab === "apps" && !isApp) continue;
    if (procTab === "ai" && !isAi) continue;
    if (procTab === "background" && isApp) continue;
    if (q && !(p.name.toLowerCase().includes(q) ||
               String(p.pid).includes(q) ||
               (p.path || "").toLowerCase().includes(q))) continue;
    list.push(p);
  }
  return { total: procList.length, apps, ai, background: procList.length - apps, list };
}

let groupCache = { key: "", groups: null };
let prevRowPos = new Map();
let prevGroupPos = new Map();

function cmpProcess(a, b) {
  if (procSort === "mem") return b.resident_bytes - a.resident_bytes;
  if (procSort === "name") return a.name.localeCompare(b.name);
  if (procSort === "threads") return b.thread_count - a.thread_count;
  if (procSort === "pid") return a.pid - b.pid;
  const d = b.cpu_percent - a.cpu_percent;
  if (Math.abs(d) >= 1.0) return d;
  const pa = prevRowPos.has(a.pid) ? prevRowPos.get(a.pid) : Number.MAX_SAFE_INTEGER;
  const pb = prevRowPos.has(b.pid) ? prevRowPos.get(b.pid) : Number.MAX_SAFE_INTEGER;
  return pa !== pb ? pa - pb : d;
}

function groupedProcesses(list) {
  const key = `${procRevision}|${procTab}|${procSort}|${procGrouped}|${procQuery}`;
  if (groupCache.key === key && groupCache.groups) return groupCache.groups;
  if (!procGrouped) {
    const rows = [...list].sort(cmpProcess);
    const flat = [{ name: "All Processes", rows, totalCpu: rows.reduce((a, p) => a + p.cpu_percent, 0), totalMem: rows.reduce((a, p) => a + p.resident_bytes, 0) }];
    groupCache = { key, groups: flat };
    return flat;
  }
  const groups = new Map();
  for (const p of list) {
    const g = groupName(p);
    if (!groups.has(g)) groups.set(g, []);
    groups.get(g).push(p);
  }
  const sorted = [...groups.entries()].map(([name, rows]) => ({
    name,
    rows: rows.sort(cmpProcess),
    totalCpu: rows.reduce((a, p) => a + p.cpu_percent, 0),
    totalMem: rows.reduce((a, p) => a + p.resident_bytes, 0),
  })).sort((a, b) => {
    if (procSort === "mem") return b.totalMem - a.totalMem;
    if (procSort === "name") return a.name.localeCompare(b.name);
    const d = b.totalCpu - a.totalCpu;
    if (Math.abs(d) >= 2.0) return d;
    const pa = prevGroupPos.has(a.name) ? prevGroupPos.get(a.name) : Number.MAX_SAFE_INTEGER;
    const pb = prevGroupPos.has(b.name) ? prevGroupPos.get(b.name) : Number.MAX_SAFE_INTEGER;
    return pa !== pb ? pa - pb : d;
  });
  prevRowPos = new Map();
  prevGroupPos = new Map();
  let seq = 0;
  for (const g of sorted) {
    prevGroupPos.set(g.name, seq++);
    for (const p of g.rows) prevRowPos.set(p.pid, seq++);
  }
  groupCache = { key, groups: sorted };
  return sorted;
}

function renderProcesses() {
  const part = partitionProcesses();
  setText($("count-all"), String(part.total));
  setText($("count-apps"), String(part.apps));
  setText($("count-ai"), String(part.ai));
  setText($("count-background"), String(part.background));
  const sorted = groupedProcesses(part.list);

  renderedPids = [];
  let rowBudget = 80;
  const html = sorted.map((g) => {
    const rows = g.rows.map((p) => {
      renderedPids.push(p.pid);
      const hist = sparkHist.get(p.pid) || [];
      const flat = hist.length >= 2 && hist.every((v) => v === 0);
      const withSpark = !flat && rowBudget-- > 0;
      return `<div class="proc-row ${p.pid === selectedPid ? "selected" : ""}" data-pid="${p.pid}">` +
        `<span class="health-dot ${healthClass(p.cpu_percent / 100)}"></span>` +
        `<span class="p-name">${esc(p.name)}</span>` +
        `<span class="p-sub">${p.pid} · ${esc(p.user)}</span>` +
        (withSpark ? `<canvas class="p-spark" data-spark="${p.pid}" width="112" height="16" style="width:56px;height:16px"></canvas>` : `<span class="p-spark${flat ? " flat" : ""}"></span>`) +
        `<span class="p-cpu">${fmtCpu(p.cpu_percent)}</span>` +
        `<span class="p-mem">${fmtBytes(p.resident_bytes)}</span></div>`;
    }).join("");
    if (!procGrouped) return `<div class="proc-group">${rows}</div>`;
    return `<div class="proc-group"><div class="proc-group-head"><span>${esc(g.name)}</span>` +
      `<span class="g-total">${g.rows.length} proc${g.rows.length === 1 ? "" : "s"} · ${fmtCpu(g.totalCpu)} · ${fmtBytes(g.totalMem)}</span></div>${rows}</div>`;
  }).join("");

  const host = $("proc-list");
  host.innerHTML = html || `<div class="muted pad">No processes match.</div>`;
  host.querySelectorAll(".proc-row").forEach((row) =>
    row.addEventListener("click", () => selectProcess(Number(row.dataset.pid), false)));
  host.querySelectorAll("canvas[data-spark]").forEach((cv) => {
    const r = cv.getBoundingClientRect();
    if (r.bottom < 0 || r.top > window.innerHeight) return;
    drawRowSpark(cv, sparkHist.get(Number(cv.dataset.spark)) || []);
  });
  updateInspectorLive();
}

function drawRowSpark(cv, hist) {
  const ctx = cv.getContext("2d");
  const w = cv.width, h = cv.height;
  ctx.clearRect(0, 0, w, h);
  if (hist.length < 2) return;
  const max = Math.max(10, ...hist);
  ctx.beginPath();
  hist.forEach((v, i) => {
    const x = (i / (hist.length - 1)) * (w - 2) + 1;
    const y = h - 2 - (v / max) * (h - 4);
    if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
  });
  ctx.strokeStyle = cssVar("--pa", "#3ee6c4");
  ctx.lineWidth = 1.5;
  ctx.stroke();
}

setInterval(() => {
  if (!uiHidden && currentSection === "processes") refreshProcesses();
}, 2000);

document.querySelectorAll("#proc-tabs .tab").forEach((t) =>
  t.addEventListener("click", () => {
    procTab = t.dataset.tab;
    document.querySelectorAll("#proc-tabs .tab").forEach((x) => x.classList.toggle("active", x === t));
    renderProcesses();
  }));
$("proc-sort").addEventListener("change", (e) => { procSort = e.target.value; renderProcesses(); });
$("proc-mode").addEventListener("click", () => {
  procGrouped = !procGrouped;
  setText($("proc-mode"), procGrouped ? "Grouped" : "Flat");
  renderProcesses();
});
let procSearchTimer = null;
$("proc-search").addEventListener("input", (e) => {
  procQuery = e.target.value.trim();
  if (procSearchTimer) clearTimeout(procSearchTimer);
  procSearchTimer = setTimeout(renderProcesses, 150);
});

// --- Verdict Inspector ------------------------------------------------------
let inspectorData = null;
let verdictTimer = null;
let verdictToken = 0;

function selectProcess(pid, scroll) {
  selectedPid = pid;
  document.querySelectorAll(".proc-row").forEach((r) =>
    r.classList.toggle("selected", Number(r.dataset.pid) === pid));
  const row = document.querySelector(`.proc-row[data-pid="${pid}"]`);
  if (scroll && row) row.scrollIntoView({ block: "center" });
  if (verdictTimer) clearTimeout(verdictTimer);
  const token = ++verdictToken;
  verdictTimer = setTimeout(async () => {
    if (token !== verdictToken || selectedPid !== pid) return;
    $("inspector").innerHTML = `<div class="muted pad">verifying signature…</div>`;
    try {
      const data = JSON.parse(await invoke("get_verdict", { pid }));
      if (token !== verdictToken || selectedPid !== pid) return;
      if (!data.found) {
        $("inspector").innerHTML = `<div class="muted pad">That process has exited.</div>`;
        return;
      }
      inspectorData = data;
      renderInspector();
    } catch (_) {}
  }, 150);
}

function updateInspectorLive() {
  if (!inspectorData || selectedPid === null) return;
  const p = procList.find((x) => x.pid === selectedPid);
  if (!p) return;
  setText($("insp-live-cpu"), fmtCpu(p.cpu_percent));
  setText($("insp-live-mem"), fmtBytes(p.resident_bytes));
}

function trustBadge(v) {
  if (v.is_apple_system) {
    return `<span class="badge-pill ok">${isMac ? "Apple System" : "Windows System"}</span>`;
  }
  if (v.notarization === "Notarized (heuristic)" || v.notarization === "Authenticode verified") {
    return `<span class="badge-pill pa">${isMac ? "Notarized" : "Authenticode Verified"}</span>`;
  }
  if (v.is_signed && v.team_id) return `<span class="badge-pill warm">Signed</span>`;
  return `<span class="badge-pill hot">${isMac ? "Ad-Hoc / Unsigned" : "Unsigned"}</span>`;
}

function renderInspector() {
  const data = inspectorData;
  const p = data.process;
  const v = data.verdict || {};
  const owned = ownUser ? p.user === ownUser : true;
  const chain = [...(data.genealogy || [])].reverse();
  const stq = v.safe_to_quit;
  const stqHtml = stq === true
    ? `<span class="safe-label yes">Safe to quit</span>`
    : stq === false
      ? `<span class="safe-label no">Do not quit</span>`
      : `<span class="safe-label unknown">No strong signal</span>`;
  const chainHtml = chain.map((c, i) =>
    `<li style="padding-left:${i * 12}px">› <button type="button" data-jump-pid="${c.pid}"><b>${esc(c.name)}</b> <span class="muted">pid ${c.pid}</span></button></li>`
  ).join("");
  const reasons = (v.safe_to_quit_reasons || []).map((r) => `<li>${esc(r)}</li>`).join("");

  $("inspector").innerHTML =
    `<div class="i-head-row"><h3>${esc(p.name)}</h3>${trustBadge(v)}</div>` +
    `<div class="i-sub">pid ${p.pid} · ${esc(p.user)} · ${p.thread_count} threads</div>` +
    `<div class="i-path">${esc(p.path || "—")}</div>` +
    `<div class="insp-quick-actions">` +
    (p.path ? `<button class="btn small" id="btn-insp-reveal" type="button">${REVEAL_LABEL}</button>` : "") +
    (p.path ? `<button class="btn small" id="btn-insp-copy" type="button">Copy Path</button>` : "") +
    `</div>` +

    `<div class="insp-card"><h4>Code Signing Verdict</h4>` +
    `<div class="verdict-summary">${esc(v.summary || "")}</div>` +
    (v.team_id ? `<div class="kv"><span class="k">Team ID</span><span class="v">${esc(v.team_id)}</span></div>` : "") +
    (v.identifier ? `<div class="kv"><span class="k">Identifier</span><span class="v">${esc(v.identifier)}</span></div>` : "") +
    `<div class="kv"><span class="k">Notarization</span><span class="v">${esc(v.notarization || "—")}</span></div>` +
    `<div class="kv"><span class="k">Hardened Runtime</span><span class="v">${v.is_hardened_runtime ? "Yes" : "No"}</span></div>` +
    ((v.authority_chain || []).length
      ? `<div class="kv"><span class="k">Signed by</span><span class="v">${esc(v.authority_chain[0])}</span></div>` : "") +
    `<div style="margin-top:6px">${stqHtml}</div>` +
    `<ul class="reason-list">${reasons}</ul></div>` +

    `<div class="insp-card"><h4>Launch Genealogy</h4>` +
    `<ul class="chain-list">${chainHtml || `<li class="muted">No ancestry available.</li>`}</ul></div>` +

    `<div class="insp-card"><h4>Resources</h4>` +
    `<div class="kv"><span class="k">CPU now</span><span class="v" id="insp-live-cpu">${fmtCpu(p.cpu_percent)}</span></div>` +
    `<div class="kv"><span class="k">CPU total</span><span class="v">${fmtDuration(p.lifetime_cpu_seconds)}</span></div>` +
    `<div class="kv"><span class="k">User / System</span><span class="v">${fmtDuration(p.user_cpu_seconds)} / ${fmtDuration(p.system_cpu_seconds)}</span></div>` +
    `<div class="kv"><span class="k">Resident memory</span><span class="v" id="insp-live-mem">${fmtBytes(p.resident_bytes)}</span></div>` +
    `<div class="kv"><span class="k">Started</span><span class="v">${new Date(p.start_epoch * 1000).toLocaleString()}</span></div></div>` +

    `<div class="insp-actions">` +
    `<button class="btn" id="btn-quit" ${owned ? "" : "disabled"} type="button">Quit</button>` +
    `<button class="btn danger" id="btn-force-quit" ${owned ? "" : "disabled"} type="button">Force Quit</button></div>` +
    (owned ? "" : `<div class="insp-note">Owned by ${esc(p.user)} — Pulse only signals your own processes.</div>`) +
    `<div class="insp-note" id="insp-note"></div>`;

  if (p.path) {
    $("btn-insp-reveal")?.addEventListener("click", () => revealPath(p.path));
    $("btn-insp-copy")?.addEventListener("click", () => copyText(p.path, "Executable path copied."));
  }
  $("inspector").querySelectorAll("[data-jump-pid]").forEach((btn) =>
    btn.addEventListener("click", () => selectProcess(Number(btn.dataset.jumpPid), true)));
  if (owned) {
    $("btn-quit").addEventListener("click", () => confirmTerminate(false));
    $("btn-force-quit").addEventListener("click", () => confirmTerminate(true));
  }
}

async function revealPath(path) {
  try {
    await invoke("reveal_in_finder", { path });
  } catch (err) {
    toast("Could not reveal path: " + err);
  }
}

async function copyText(text, okMsg) {
  try {
    await navigator.clipboard.writeText(text);
    toast(okMsg || "Copied to clipboard.");
  } catch (_) {
    toast("Clipboard write unavailable.");
  }
}

// --- Modal & Terminate ------------------------------------------------------
let modalResolve = null;
function showModal({ title, body, confirmLabel }) {
  $("modal-title").textContent = title;
  $("modal-body").textContent = body;
  $("modal-confirm").textContent = confirmLabel;
  $("modal-backdrop").classList.remove("hidden");
  return new Promise((res) => { modalResolve = res; });
}
function closeModal(val) {
  $("modal-backdrop").classList.add("hidden");
  if (modalResolve) { const r = modalResolve; modalResolve = null; r(val); }
}
$("modal-cancel").addEventListener("click", () => closeModal(false));
$("modal-confirm").addEventListener("click", () => closeModal(true));
$("modal-backdrop").addEventListener("click", (e) => {
  if (e.target === $("modal-backdrop")) closeModal(false);
});

async function confirmTerminate(force) {
  if (!inspectorData) return;
  const p = inspectorData.process;
  const v = inspectorData.verdict || {};
  let body = force
    ? "SIGKILL ends the process immediately. Any unsaved work in it will be lost."
    : "SIGTERM asks the process to exit cleanly. It may prompt to save.";
  if (v.safe_to_quit === false) {
    body += `\n\nPulse's verdict is: Do not quit. ${(v.safe_to_quit_reasons || [])[0] || ""}`;
  }
  const ok = await showModal({
    title: `${force ? "Force quit" : "Quit"} ${p.name}?`,
    body,
    confirmLabel: force ? "Force Quit" : "Quit",
  });
  if (!ok) return;
  const note = $("insp-note");
  try {
    const res = JSON.parse(await invoke("terminate_process", {
      pid: p.pid, startEpoch: p.start_epoch, force,
    }));
    if (note) {
      note.textContent = res.message;
      note.classList.toggle("error", res.result !== "signalled");
    }
    if (res.result === "signalled") setTimeout(refreshProcesses, 600);
  } catch (err) {
    if (note) { note.textContent = String(err); note.classList.add("error"); }
  }
}

// --- Fleet ------------------------------------------------------------------
let fleetData = null;
async function refreshFleet() {
  try {
    fleetData = JSON.parse(await invoke("get_fleet"));
    const top = JSON.parse(await invoke("get_top_processes"));
    const peers = fleetData.peers || [];
    setText($("nav-fleet-count"), peers.length > 0 ? String(peers.length + 1) : "");
    renderFleet(top);
  } catch (_) {}
}
$("btn-fleet-refresh").addEventListener("click", refreshFleet);

function renderFleet(top) {
  if (!fleetData) return;
  const tm = fleetData.this_mac;
  const peers = fleetData.peers || [];
  const online = lastEngines.filter((e) => e.online);
  const enginesHtml = online.length
    ? online.map((e) => {
        const n = (e.loaded_models || []).length;
        const tps = engineTps(e);
        return `<div class="fleet-row"><span class="fl">${esc(engineName(e.kind))}</span><span class="fv">${n} models${tps !== null ? " · " + tps.toFixed(1) + " tok/s" : ""}</span></div>`;
      }).join("")
    : `<div class="muted">No local engines online.</div>`;
  const peersHtml = peers.length
    ? peers.map((p) =>
        `<div class="fleet-row"><span class="fl">${esc(p.name)}</span><span class="fv">${p.engines} eng · ${p.models} mod · ${fmtPct(p.cpu_fraction)}</span></div>`).join("")
    : `<div class="muted">No other Pulse Macs on this LAN yet.</div>`;
  const hotHtml = (top || []).slice(0, 4).map((p) =>
    `<div class="fleet-row"><span class="fl">${esc(p.name)}</span><span class="fv">${fmtCpu(p.cpu_percent)}</span></div>`).join("");

  $("fleet-side").innerHTML =
    `<div class="fleet-card"><h4>This Mac</h4>` +
    `<div class="fleet-row"><span class="fl">CPU</span><span class="fv">${fmtPct(tm.cpu_fraction)}</span></div>` +
    `<div class="fleet-row"><span class="fl">Memory free</span><span class="fv">${fmtPct(tm.mem_free_fraction)}</span></div>` +
    `<div class="fleet-row"><span class="fl">Processes</span><span class="fv">${tm.processes}</span></div></div>` +
    `<div class="fleet-card"><h4>Local Engines</h4>${enginesHtml}</div>` +
    `<div class="fleet-card"><h4>Discovered Peers (${peers.length})</h4>${peersHtml}</div>` +
    `<div class="fleet-card"><h4>Hottest Processes</h4>${hotHtml || `<div class="muted">—</div>`}</div>`;
  drawFleetCanvas();
}

function drawFleetCanvas() {
  const cv = $("fleet-canvas");
  if (!cv || currentSection !== "fleet" || !fleetData) return;
  const dpr = window.devicePixelRatio || 1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if (w === 0) return;
  const pw = Math.round(w * dpr), ph = Math.round(h * dpr);
  if (cv.width !== pw || cv.height !== ph) { cv.width = pw; cv.height = ph; }
  const ctx = cv.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);

  const brand = cssVar("--pa", "#3ee6c4");
  const violet = cssVar("--violet", "#a78bfa");
  const text = cssVar("--text", "#eef2f7");
  const muted = cssVar("--muted", "#94a0b2");
  const hairline = cssVar("--hairline", "rgba(255,255,255,0.06)");
  const cx = w / 2, cy = h / 2;
  const R = Math.min(w, h) / 2 - 64;

  // Concentric observatory radar rings
  for (const r of [84, Math.max(120, R)]) {
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, Math.PI * 2);
    ctx.strokeStyle = hairline;
    ctx.lineWidth = 1;
    ctx.setLineDash([4, 5]);
    ctx.stroke();
  }
  ctx.setLineDash([]);

  // Ambient center glow
  const glow = ctx.createRadialGradient(cx, cy, 4, cx, cy, 96);
  glow.addColorStop(0, brand + "26");
  glow.addColorStop(1, brand + "00");
  ctx.fillStyle = glow;
  ctx.beginPath();
  ctx.arc(cx, cy, 96, 0, Math.PI * 2);
  ctx.fill();

  const online = lastEngines.filter((e) => e.online);
  online.forEach((e, i) => {
    const a = (i / Math.max(1, online.length)) * Math.PI * 2 - Math.PI / 2;
    const x = cx + Math.cos(a) * 84, y = cy + Math.sin(a) * 84;
    ctx.beginPath(); ctx.moveTo(cx, cy); ctx.lineTo(x, y);
    ctx.strokeStyle = violet + "66"; ctx.lineWidth = 1.25; ctx.stroke();
    ctx.beginPath(); ctx.arc(x, y, 5, 0, Math.PI * 2); ctx.fillStyle = violet; ctx.fill();
    ctx.fillStyle = muted; ctx.font = "500 11px -apple-system, sans-serif";
    ctx.textAlign = "center"; ctx.fillText(engineName(e.kind), x, y + 17);
  });

  const peers = fleetData.peers || [];
  peers.forEach((p, i) => {
    const a = (i / Math.max(1, peers.length)) * Math.PI * 2 - Math.PI / 2 + 0.45;
    const x = cx + Math.cos(a) * R, y = cy + Math.sin(a) * R;
    ctx.beginPath(); ctx.moveTo(cx, cy); ctx.lineTo(x, y);
    ctx.strokeStyle = brand + "55"; ctx.lineWidth = 1.5; ctx.stroke();
    ctx.beginPath(); ctx.arc(x, y, 10, 0, Math.PI * 2); ctx.fillStyle = brand; ctx.fill();
    ctx.fillStyle = text; ctx.font = "600 12px -apple-system, sans-serif"; ctx.textAlign = "center";
    ctx.fillText(p.name, x, y - 16);
    ctx.fillStyle = muted; ctx.font = "11px -apple-system, sans-serif";
    ctx.fillText(`${p.engines} eng · ${p.models} mod · CPU ${fmtPct(p.cpu_fraction)}`, x, y + 25);
  });

  // Center node with CPU load arc
  const cpuFrac = Math.max(0, Math.min(1, fleetData.this_mac.cpu_fraction || 0));
  ctx.beginPath();
  ctx.arc(cx, cy, 20, -Math.PI / 2, -Math.PI / 2 + cpuFrac * Math.PI * 2);
  ctx.strokeStyle = brand;
  ctx.lineWidth = 3;
  ctx.stroke();

  ctx.beginPath(); ctx.arc(cx, cy, 14, 0, Math.PI * 2); ctx.fillStyle = brand; ctx.fill();
  ctx.fillStyle = text; ctx.font = "650 13px -apple-system, sans-serif"; ctx.textAlign = "center";
  ctx.fillText(fleetData.this_mac.name || "This Mac", cx, cy - 28);
  ctx.fillStyle = muted; ctx.font = "11px -apple-system, sans-serif";
  ctx.fillText(`CPU ${fmtPct(cpuFrac)} · ${online.length} local engines`, cx, cy + 36);
}
setInterval(() => {
  if (!uiHidden && currentSection === "fleet") refreshFleet();
}, 5000);
window.addEventListener("resize", () => {
  if (currentSection === "fleet") drawFleetCanvas();
  if (currentSection === "history" && lastHistoryQuery) renderHistoryCharts();
});

// --- System: Storage Volumes, S.M.A.R.T. Health & Startup -------------------
let storageData = null;
async function refreshStorageOverview() {
  try {
    storageData = JSON.parse(await invoke("get_storage_overview"));
    renderStorageViews();
  } catch (_) {}
}
async function refreshStorageSummary() {
  await refreshStorageOverview();
}
$("btn-disk-refresh").addEventListener("click", async () => {
  toast("Checking physical disk S.M.A.R.T. status…");
  try {
    storageData = JSON.parse(await invoke("refresh_disk_health"));
    renderStorageViews();
    toast("S.M.A.R.T. health updated.");
  } catch (e) {
    toast("Disk check failed: " + e);
  }
});

function smartBadge(status) {
  const st = String(status || "").toLowerCase();
  if (st === "verified") return `<span class="badge-pill ok">Verified</span>`;
  if (st === "failing") return `<span class="badge-pill hot">Failing — Back up now</span>`;
  return `<span class="badge-pill">Unknown</span>`;
}

function renderStorageViews() {
  if (!storageData) return;
  const vols = storageData.volumes || [];
  const disks = storageData.disks || [];

  // Overview summary card
  const ov = $("ov-storage");
  if (vols.length) {
    const primary = vols[0];
    const barCls = primary.used_pct >= 90 ? "hot" : primary.used_pct >= 80 ? "warm" : "";
    const smartSummary = disks.length
      ? disks.some((d) => String(d.status).toLowerCase() === "failing")
        ? `<span class="badge-pill hot">S.M.A.R.T. Failing</span>`
        : `<span class="badge-pill ok">S.M.A.R.T. Verified (${disks.filter((d) => String(d.status).toLowerCase() === "verified").length}/${disks.length})</span>`
      : `<span class="badge-pill">S.M.A.R.T. pending</span>`;
    ov.innerHTML =
      `<div><div class="vol-mini-head"><strong>${esc(primary.name)}</strong><span>${fmtBytes(primary.used_bytes)} / ${fmtBytes(primary.total_bytes)} (${primary.used_pct.toFixed(0)}%)</span></div>` +
      `<div class="bar"><div class="${barCls}" style="width:${Math.min(100, primary.used_pct).toFixed(1)}%"></div></div>` +
      `<div class="vol-mini-meta"><span>${fmtBytes(primary.free_bytes)} available · ${vols.length} volume${vols.length === 1 ? "" : "s"}</span>${smartSummary}</div></div>`;
  } else {
    ov.innerHTML = `<div class="muted">No mounted volumes detected.</div>`;
  }

  // System -> Mounted Volumes
  setText($("vol-count"), `${vols.length} mounted`);
  const vl = $("volumes-list");
  vl.innerHTML = vols.length ? vols.map((v) => {
    const barCls = v.used_pct >= 90 ? "hot" : v.used_pct >= 80 ? "warm" : "";
    return `<div class="volume-item">` +
      `<div class="volume-top"><strong>${esc(v.name)}</strong><span>${v.used_pct.toFixed(1)}% used</span></div>` +
      `<div class="bar"><div class="${barCls}" style="width:${Math.min(100, v.used_pct).toFixed(1)}%"></div></div>` +
      `<div class="volume-meta"><span>${fmtBytes(v.used_bytes)} used · ${fmtBytes(v.free_bytes)} free of ${fmtBytes(v.total_bytes)} · ${esc(v.fs_type)}</span>` +
      `<button class="btn ghost small" data-reveal="${esc(v.mount_point)}" type="button">Reveal</button></div></div>`;
  }).join("") : `<div class="muted">No mounted volumes detected.</div>`;
  vl.querySelectorAll("[data-reveal]").forEach((btn) =>
    btn.addEventListener("click", () => revealPath(btn.dataset.reveal)));

  // System -> S.M.A.R.T. Disks
  const sl = $("smart-list");
  sl.innerHTML = disks.length ? disks.map((d) => {
    const title = d.media_name || d.device;
    const meta = [d.device, d.protocol, d.solid_state === true ? "SSD" : d.solid_state === false ? "HDD" : null]
      .filter(Boolean).join(" · ");
    return `<div class="smart-item">` +
      `<div class="smart-top"><strong>${esc(title)}</strong>${smartBadge(d.status)}</div>` +
      `<div class="smart-meta"><span>${esc(meta)}</span><span>checked ${relTime(d.checked_at)}</span></div></div>`;
  }).join("") : `<div class="muted">Scanning physical disks…</div>`;
}

// Startup items
let startupItems = [];
let startupSource = "all";
let startupQuery = "";

async function refreshStartup() {
  try {
    startupItems = JSON.parse(await invoke("get_startup"));
    renderStartup();
  } catch (_) {}
}
function renderStartup() {
  const q = startupQuery.toLowerCase();
  const filtered = startupItems.filter((i) => {
    if (startupSource !== "all" && i.source !== startupSource) return false;
    if (q && !(i.label.toLowerCase().includes(q) || (i.executable || "").toLowerCase().includes(q))) return false;
    return true;
  });
  setText($("startup-count"), `${filtered.length} of ${startupItems.length} items`);
  const body = $("startup-body");
  if (!filtered.length) {
    body.innerHTML = `<tr><td colspan="6" class="muted">No matching launchd items.</td></tr>`;
    return;
  }
  body.innerHTML = filtered.map((i) => {
    const prog = i.executable ? [i.executable, ...(i.arguments || [])].join(" ") : "—";
    const stateBadge = i.is_enabled
      ? `<span class="badge-pill ok">Enabled</span>`
      : `<span class="badge-pill">Disabled</span>`;
    return `<tr><td class="s-label">${esc(i.label)}</td>` +
      `<td class="s-prog">${esc(prog)}</td>` +
      `<td>${esc(i.source)}</td>` +
      `<td>${i.run_at_load ? "Yes" : "No"}</td>` +
      `<td>${stateBadge}</td>` +
      `<td><button class="btn ghost small" data-reveal="${esc(i.plist_path)}" type="button">Reveal</button></td></tr>`;
  }).join("");
  body.querySelectorAll("[data-reveal]").forEach((btn) =>
    btn.addEventListener("click", () => revealPath(btn.dataset.reveal)));
}
document.querySelectorAll("#startup-tabs .tab").forEach((t) =>
  t.addEventListener("click", () => {
    startupSource = t.dataset.source;
    document.querySelectorAll("#startup-tabs .tab").forEach((x) => x.classList.toggle("active", x === t));
    renderStartup();
  }));
$("startup-search").addEventListener("input", (e) => { startupQuery = e.target.value.trim(); renderStartup(); });

// --- Settings & Change Journal ----------------------------------------------
let settingsState = null;
let thresholdDraft = null;

function syncSettingsControls() {
  document.querySelectorAll("#set-appearance-seg .seg-btn").forEach((b) =>
    b.classList.toggle("active", b.dataset.val === appearanceMode));
  if (!settingsState) return;
  const s = settingsState.settings;
  const samp = String(Math.round(s.sampling_interval));
  document.querySelectorAll("#set-sampling-seg .seg-btn").forEach((b) =>
    b.classList.toggle("active", b.dataset.val === samp));
  $("set-pressure").checked = !!s.pressure_alert_enabled;
  $("set-dock").checked = !!s.live_dock_icon;
  if (thresholdDraft === null) {
    $("set-threshold").value = String(s.cpu_alert_threshold);
    setText($("threshold-val"), fmtPct(s.cpu_alert_threshold));
  }
}

function renderSettings(data) {
  settingsState = data;
  appearanceMode = data.settings.appearance_mode;
  applyTheme();
  syncSettingsControls();
  renderJournal(data.journal);
}

function renderJournal(entries) {
  const host = $("journal-list");
  const list = Array.isArray(entries) ? entries.slice(0, 8) : [];
  if (!list.length) {
    host.innerHTML = `<div class="muted" style="padding:6px 0">No recorded changes yet. Settings and license updates appear here with safe undo.</div>`;
    return;
  }
  host.innerHTML = list.map((e) => {
    let state = "";
    if (e.undone) state = `<span class="j-state">Undone</span>`;
    else if (e.can_undo) state = `<button class="btn small" data-undo="${esc(e.id)}" type="button">Undo</button>`;
    else if (e.undoKey) state = `<span class="j-state">Superseded</span>`;
    return `<div class="journal-entry"><div class="j-main">` +
      `<div class="j-action">${esc(e.action)}</div>` +
      `<div class="j-detail">${esc(e.detail || "")}</div>` +
      `<div class="j-when">${relTime(e.timestamp)}</div></div>${state}</div>`;
  }).join("");
  host.querySelectorAll("[data-undo]").forEach((b) =>
    b.addEventListener("click", async () => {
      try {
        const res = JSON.parse(await invoke("journal_undo", { id: b.dataset.undo }));
        setText($("journal-note"), res.note || "");
        renderSettings({ settings: res.settings, journal: res.journal });
        thresholdDraft = null;
        $("threshold-pending").classList.add("hidden");
      } catch (_) {}
    }));
}

async function refreshSettings() {
  try { renderSettings(JSON.parse(await invoke("get_settings"))); } catch (_) {}
}

document.querySelectorAll("#set-appearance-seg .seg-btn").forEach((b) =>
  b.addEventListener("click", async () => {
    renderSettings(JSON.parse(await invoke("set_appearance", { mode: b.dataset.val })));
  }));
document.querySelectorAll("#set-sampling-seg .seg-btn").forEach((b) =>
  b.addEventListener("click", async () => {
    renderSettings(JSON.parse(await invoke("set_sampling", { interval: Number(b.dataset.val) })));
  }));
$("set-pressure").addEventListener("change", async (e) => {
  renderSettings(JSON.parse(await invoke("set_pressure_alert", { enabled: e.target.checked })));
});
$("set-dock").addEventListener("change", async (e) => {
  renderSettings(JSON.parse(await invoke("set_live_dock", { enabled: e.target.checked })));
});
$("set-threshold").addEventListener("input", (e) => {
  const v = Number(e.target.value);
  const current = settingsState ? settingsState.settings.cpu_alert_threshold : 0.9;
  setText($("threshold-val"), fmtPct(v));
  if (Math.abs(v - current) < 1e-9) {
    thresholdDraft = null;
    $("threshold-pending").classList.add("hidden");
    return;
  }
  thresholdDraft = v;
  setText($("threshold-pending-text"),
    `Pending: CPU alert threshold ${fmtPct(current)} → ${fmtPct(v)} (recorded in change journal with undo).`);
  $("threshold-pending").classList.remove("hidden");
});
$("btn-threshold-apply").addEventListener("click", async () => {
  if (thresholdDraft === null) return;
  const v = thresholdDraft;
  thresholdDraft = null;
  $("threshold-pending").classList.add("hidden");
  renderSettings(JSON.parse(await invoke("apply_cpu_threshold", { value: v })));
  setText($("threshold-val"), fmtPct(v));
});
$("btn-threshold-discard").addEventListener("click", () => {
  thresholdDraft = null;
  $("threshold-pending").classList.add("hidden");
  syncSettingsControls();
});

async function copyDiagnostics() {
  try {
    const json = await invoke("export_diagnostics");
    await copyText(json, "Diagnostics JSON copied to clipboard.");
  } catch (e) {
    toast("Export failed: " + e);
  }
}
$("btn-export-diag").addEventListener("click", copyDiagnostics);

// --- Licensing --------------------------------------------------------------
function renderLicense(st) {
  const chip = $("license-chip");
  const stateEl = $("license-state");
  const msg = $("license-msg");
  const form = $("license-form");
  msg.classList.remove("error");
  if (st.state === "active" && st.source === "microsoft-store") {
    chip.textContent = "Microsoft Store";
    chip.classList.add("active");
    setText($("license-sub"), "Microsoft Store Entitlement");
    stateEl.textContent = "Activated via Microsoft Store — license managed by your Microsoft account.";
    if (form) form.classList.add("hidden");
    return;
  }
  if (form) form.classList.remove("hidden");
  if (st.state === "active") {
    chip.textContent = "license: active";
    chip.classList.add("active");
    stateEl.textContent = `Activated — serial ${st.serial_id}` +
      (st.bound ? ` (issued for this ${isMac ? "Mac" : "PC"})` : "") +
      (st.expires ? ` · expires ${new Date(st.expires * 1000).toLocaleDateString()}` : " · perpetual");
    $("btn-deactivate").classList.remove("hidden");
  } else if (st.state === "invalid") {
    chip.textContent = "license: invalid";
    chip.classList.remove("active");
    stateEl.textContent = "Stored serial failed verification.";
    msg.textContent = `verification error: ${st.error}`;
    msg.classList.add("error");
    $("btn-deactivate").classList.remove("hidden");
  } else {
    chip.textContent = "license: not activated";
    chip.classList.remove("active");
    stateEl.textContent = "Not activated. Enter an Ed25519 serial to activate.";
    $("btn-deactivate").classList.add("hidden");
  }
}
async function refreshLicense() {
  try { renderLicense(JSON.parse(await invoke("license_status"))); } catch (_) {}
}
refreshLicense();

$("btn-activate").addEventListener("click", async () => {
  const serial = $("serial-input").value.trim();
  if (!serial) return;
  armLoader($("license-loader"));
  $("license-loader").classList.remove("hidden");
  try {
    const st = JSON.parse(await invoke("license_activate", { serial }));
    renderLicense(st);
    if (st.state === "active") {
      $("serial-input").value = "";
      setText($("license-msg"), "Serial verified and stored in the keychain.");
      toast("Pulse AI license activated.");
    }
    if (currentSection === "settings") refreshSettings();
  } finally {
    $("license-loader").classList.add("hidden");
    disarmLoader($("license-loader"));
  }
});
$("btn-deactivate").addEventListener("click", async () => {
  renderLicense(JSON.parse(await invoke("license_deactivate")));
  setText($("license-msg"), "Stored serial removed from the keychain.");
  if (currentSection === "settings") refreshSettings();
});

// --- ⌘K Command Palette & Keyboard Shortcuts --------------------------------
const PALETTE_SECTIONS = [
  ["overview", "Overview", `${MOD_GLYPH}1`],
  ["history", "History & Trends", `${MOD_GLYPH}2`],
  ["processes", "Processes", `${MOD_GLYPH}3`],
  ["cockpit", "AI Cockpit", `${MOD_GLYPH}4`],
  ["models", "Model Library", `${MOD_GLYPH}5`],
  ["fleet", "Fleet", `${MOD_GLYPH}6`],
  ["system", "System & Hardware", `${MOD_GLYPH}7`],
  ["settings", "Settings", `${MOD_GLYPH}8`],
];

let paletteOpen = false;
let paletteEntries = [];
let paletteIndex = 0;
let paletteListCache = [];

function fuzzyMatch(query, title) {
  if (!query) return true;
  const q = query.toLowerCase(), t = title.toLowerCase();
  let i = 0;
  for (const ch of t) { if (ch === q[i]) i++; if (i === q.length) return true; }
  return i === q.length;
}

async function openPalette() {
  paletteOpen = true;
  $("palette-backdrop").classList.remove("hidden");
  const input = $("palette-input");
  input.value = "";
  let top = [];
  try { top = JSON.parse(await invoke("get_top_processes")); } catch (_) {}
  paletteEntries = [
    ...PALETTE_SECTIONS.map(([id, title, kbd]) => ({ type: "section", id, title, badge: "View", kind: kbd })),
    { type: "action", id: "theme-toggle", title: "Toggle Dark / Light Theme", badge: "Action", kind: "Appearance" },
    { type: "action", id: "refresh-ai", title: "Refresh Local AI Engines", badge: "Action", kind: "AI Cockpit" },
    { type: "action", id: "refresh-models", title: "Rescan Model Library", badge: "Action", kind: "Models" },
    { type: "action", id: "refresh-disks", title: "Re-check Disk S.M.A.R.T. Health", badge: "Action", kind: "System" },
    { type: "action", id: "copy-diag", title: "Copy System Diagnostics JSON", badge: "Action", kind: "Support" },
    ...top.slice(0, 12).map((p) => ({
      type: "process", pid: p.pid, title: p.name, badge: "Process",
      kind: `pid ${p.pid} · ${fmtCpu(p.cpu_percent)} · ${fmtBytes(p.resident_bytes)}`,
    })),
  ];
  paletteIndex = 0;
  renderPalette("");
  input.focus();
}

function closePalette() {
  paletteOpen = false;
  $("palette-backdrop").classList.add("hidden");
}

function renderPalette(query) {
  const matches = paletteEntries.filter((e) => fuzzyMatch(query, e.title) || fuzzyMatch(query, e.kind));
  if (paletteIndex >= matches.length) paletteIndex = Math.max(0, matches.length - 1);
  const list = $("palette-list");
  list.innerHTML = matches.length
    ? matches.map((e, i) =>
        `<li data-i="${i}" class="${i === paletteIndex ? "active" : ""}">` +
        `<span class="pl-badge ${e.type === "action" ? "act" : ""}">${esc(e.badge)}</span>` +
        `<span>${esc(e.title)}</span><span class="pl-kind">${esc(e.kind)}</span></li>`).join("")
    : `<li class="empty">No matches</li>`;
  list.querySelectorAll("li[data-i]").forEach((li) =>
    li.addEventListener("click", () => {
      paletteIndex = Number(li.dataset.i);
      runPaletteSelection(matches);
    }));
  paletteListCache = matches;
}

async function runPaletteSelection(matches) {
  const e = matches[paletteIndex];
  if (!e) return;
  closePalette();
  if (e.type === "section") {
    showSection(e.id);
  } else if (e.type === "action") {
    if (e.id === "theme-toggle") {
      const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
      renderSettings(JSON.parse(await invoke("set_appearance", { mode: next })));
      toast(`Switched to ${next} theme.`);
    } else if (e.id === "refresh-ai") {
      showSection("cockpit");
      $("btn-cockpit-refresh").click();
    } else if (e.id === "refresh-models") {
      showSection("models");
      refreshInventory();
    } else if (e.id === "refresh-disks") {
      showSection("system");
      $("btn-disk-refresh").click();
    } else if (e.id === "copy-diag") {
      copyDiagnostics();
    }
  } else {
    procTab = "all";
    procQuery = "";
    $("proc-search").value = "";
    document.querySelectorAll("#proc-tabs .tab").forEach((x) =>
      x.classList.toggle("active", x.dataset.tab === "all"));
    focusPid = e.pid;
    showSection("processes");
    refreshProcesses();
  }
}

$("palette-input").addEventListener("input", (e) => {
  paletteIndex = 0;
  renderPalette(e.target.value.trim());
});
$("palette-input").addEventListener("keydown", (e) => {
  const matches = paletteListCache;
  if (e.key === "ArrowDown") {
    e.preventDefault();
    paletteIndex = Math.min(matches.length - 1, paletteIndex + 1);
    renderPalette($("palette-input").value.trim());
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    paletteIndex = Math.max(0, paletteIndex - 1);
    renderPalette($("palette-input").value.trim());
  } else if (e.key === "Enter") {
    e.preventDefault();
    runPaletteSelection(matches);
  }
});
$("palette-backdrop").addEventListener("click", (e) => {
  if (e.target === $("palette-backdrop")) closePalette();
});

document.addEventListener("keydown", (e) => {
  const mod = e.metaKey || e.ctrlKey;
  if (mod && e.key.toLowerCase() === "k") {
    e.preventDefault();
    if (paletteOpen) closePalette(); else openPalette();
    return;
  }
  if (e.key === "Escape") {
    if (paletteOpen) { closePalette(); return; }
    if (!$("modal-backdrop").classList.contains("hidden")) { closeModal(false); return; }
  }
  if (mod && e.key >= "1" && e.key <= "8") {
    e.preventDefault();
    showSection(SECTION_ORDER[Number(e.key) - 1]);
    return;
  }
  if (mod && e.key.toLowerCase() === "f") {
    const target = currentSection === "processes" ? $("proc-search")
      : currentSection === "models" ? $("inv-search")
      : currentSection === "system" ? $("startup-search") : null;
    if (target) { e.preventDefault(); target.focus(); target.select(); }
    return;
  }
  // Arrow navigation in Processes list when not typing in an input
  if (currentSection === "processes" && !paletteOpen &&
      document.activeElement?.tagName !== "INPUT" && document.activeElement?.tagName !== "SELECT") {
    if ((e.key === "ArrowDown" || e.key === "ArrowUp") && renderedPids.length) {
      e.preventDefault();
      const idx = renderedPids.indexOf(selectedPid);
      const next = e.key === "ArrowDown"
        ? (idx < 0 ? 0 : Math.min(renderedPids.length - 1, idx + 1))
        : (idx <= 0 ? 0 : idx - 1);
      selectProcess(renderedPids[next], true);
    }
  }
});

// --- init -------------------------------------------------------------------
applyTheme();
loadSystemProfile();
refreshSettings();
refreshHistory();
refreshInsights();
refreshStorageSummary();
