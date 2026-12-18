//! Pure-Rust anti-aliased Obsidian Glass live monitoring icon renderer
//! for the Windows 11 taskbar and system tray — visually mirrors macOS's
//! CoreGraphics `PulseDockView` (dual CPU/GPU arcs, centered live CPU %,
//! glowing waveform with gradient fill, Memory pill bar, and AI jewel).

use std::f32::consts::PI;

#[derive(Clone, Copy)]
struct Rgba(f32, f32, f32, f32);

const MINT: Rgba = Rgba(0.243, 0.902, 0.769, 1.0);
const VIOLET: Rgba = Rgba(0.655, 0.545, 0.980, 1.0);
const SKY: Rgba = Rgba(0.220, 0.741, 0.973, 1.0);
const AMBER: Rgba = Rgba(0.961, 0.620, 0.043, 1.0);
const CORAL: Rgba = Rgba(0.941, 0.322, 0.322, 1.0);
const WHITE: Rgba = Rgba(0.953, 0.973, 0.992, 1.0);

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp01((x - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

/// Signed distance to an axis-aligned rounded box centered at (cx, cy) with half-size (hx, hy) and corner radius r.
fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// Unsigned distance from point P to segment AB.
fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 1e-6 {
        clamp01(((px - ax) * dx + (py - ay) * dy) / len2)
    } else {
        0.0
    };
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// Unsigned distance from P to circular arc centered at (cx, cy), radius `rad`,
/// spanning clockwise from `start_deg` over `sweep_deg` (0° = +X, 90° = +Y downward).
fn dist_arc(px: f32, py: f32, cx: f32, cy: f32, rad: f32, start_deg: f32, sweep_deg: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    let mut ang = dy.atan2(dx).to_degrees();
    if ang < 0.0 {
        ang += 360.0;
    }
    let mut rel = ang - start_deg;
    while rel < 0.0 {
        rel += 360.0;
    }
    while rel >= 360.0 {
        rel -= 360.0;
    }
    if rel <= sweep_deg {
        (dx.hypot(dy) - rad).abs()
    } else {
        let a0 = start_deg * PI / 180.0;
        let a1 = (start_deg + sweep_deg) * PI / 180.0;
        let d0 = (px - (cx + rad * a0.cos())).hypot(py - (cy + rad * a0.sin()));
        let d1 = (px - (cx + rad * a1.cos())).hypot(py - (cy + rad * a1.sin()));
        d0.min(d1)
    }
}

fn blend_pixel(buf: &mut [u8], idx: usize, col: Rgba, alpha: f32) {
    let a = clamp01(alpha * col.3);
    if a <= 0.001 {
        return;
    }
    let dst_r = buf[idx] as f32 / 255.0;
    let dst_g = buf[idx + 1] as f32 / 255.0;
    let dst_b = buf[idx + 2] as f32 / 255.0;
    let dst_a = buf[idx + 3] as f32 / 255.0;

    let out_a = a + dst_a * (1.0 - a);
    if out_a <= 1e-5 {
        return;
    }
    let out_r = (col.0 * a + dst_r * dst_a * (1.0 - a)) / out_a;
    let out_g = (col.1 * a + dst_g * dst_a * (1.0 - a)) / out_a;
    let out_b = (col.2 * a + dst_b * dst_a * (1.0 - a)) / out_a;

    buf[idx] = (clamp01(out_r) * 255.0).round() as u8;
    buf[idx + 1] = (clamp01(out_g) * 255.0).round() as u8;
    buf[idx + 2] = (clamp01(out_b) * 255.0).round() as u8;
    buf[idx + 3] = (clamp01(out_a) * 255.0).round() as u8;
}

/// Clean geometric vector strokes for digits '0'..'9' and '%' in normalized [0..1] x [0..1] box.
fn glyph_segments(ch: char) -> &'static [((f32, f32), (f32, f32))] {
    match ch {
        '0' => &[
            ((0.15, 0.12), (0.85, 0.12)),
            ((0.85, 0.12), (0.85, 0.88)),
            ((0.85, 0.88), (0.15, 0.88)),
            ((0.15, 0.88), (0.15, 0.12)),
        ],
        '1' => &[
            ((0.30, 0.24), (0.55, 0.10)),
            ((0.55, 0.10), (0.55, 0.90)),
            ((0.25, 0.90), (0.85, 0.90)),
        ],
        '2' => &[
            ((0.15, 0.20), (0.85, 0.12)),
            ((0.85, 0.12), (0.85, 0.45)),
            ((0.85, 0.45), (0.15, 0.88)),
            ((0.15, 0.88), (0.88, 0.88)),
        ],
        '3' => &[
            ((0.15, 0.12), (0.85, 0.12)),
            ((0.85, 0.12), (0.85, 0.88)),
            ((0.26, 0.50), (0.85, 0.50)),
            ((0.15, 0.88), (0.85, 0.88)),
        ],
        '4' => &[
            ((0.15, 0.12), (0.15, 0.54)),
            ((0.15, 0.54), (0.90, 0.54)),
            ((0.72, 0.12), (0.72, 0.90)),
        ],
        '5' => &[
            ((0.85, 0.12), (0.15, 0.12)),
            ((0.15, 0.12), (0.15, 0.48)),
            ((0.15, 0.48), (0.85, 0.48)),
            ((0.85, 0.48), (0.85, 0.88)),
            ((0.85, 0.88), (0.15, 0.88)),
        ],
        '6' => &[
            ((0.82, 0.12), (0.15, 0.12)),
            ((0.15, 0.12), (0.15, 0.88)),
            ((0.15, 0.88), (0.85, 0.88)),
            ((0.85, 0.88), (0.85, 0.50)),
            ((0.85, 0.50), (0.15, 0.50)),
        ],
        '7' => &[
            ((0.14, 0.12), (0.88, 0.12)),
            ((0.88, 0.12), (0.42, 0.90)),
        ],
        '8' => &[
            ((0.15, 0.12), (0.85, 0.12)),
            ((0.85, 0.12), (0.85, 0.88)),
            ((0.85, 0.88), (0.15, 0.88)),
            ((0.15, 0.88), (0.15, 0.12)),
            ((0.15, 0.50), (0.85, 0.50)),
        ],
        '9' => &[
            ((0.85, 0.50), (0.15, 0.50)),
            ((0.15, 0.50), (0.15, 0.12)),
            ((0.15, 0.12), (0.85, 0.12)),
            ((0.85, 0.12), (0.85, 0.88)),
            ((0.85, 0.88), (0.18, 0.88)),
        ],
        '%' => &[
            ((0.15, 0.88), (0.85, 0.12)),
            ((0.22, 0.22), (0.24, 0.24)),
            ((0.76, 0.76), (0.78, 0.78)),
        ],
        _ => &[],
    }
}

/// Render a crisp Obsidian Glass live monitoring RGBA icon (`size` x `size` px).
/// Returns `size * size * 4` RGBA8 bytes.
#[allow(dead_code)]
pub fn render_live_icon(
    size: u32,
    cpu: f64,
    gpu: Option<f64>,
    mem: f64,
    ai_state: i64,
    history: &[f64],
) -> Vec<u8> {
    let s = size as f32;
    let mut buf = vec![0u8; (size * size * 4) as usize];

    let cpu_f = (cpu as f32).clamp(0.0, 1.0);
    let gpu_f = gpu.map(|g| (g as f32).clamp(0.0, 1.0));
    let mem_f = (mem as f32).clamp(0.0, 1.0);

    let cpu_col = if cpu_f < 0.60 {
        MINT
    } else if cpu_f < 0.85 {
        AMBER
    } else {
        CORAL
    };
    let mem_col = if mem_f < 0.72 {
        SKY
    } else if mem_f < 0.88 {
        AMBER
    } else {
        CORAL
    };

    // Squircle geometry (crisp full-presence Windows 11 taskbar proportions)
    let pad = s * 0.045;
    let half = s * 0.5 - pad;
    let radius = (half * 2.0) * 0.23;
    let cx = s * 0.5;
    let cy = s * 0.5;

    let dial_cx = s * 0.5;
    let dial_cy = s * 0.43;
    let outer_r = s * 0.30;
    let outer_w = s * 0.056;
    let inner_r = s * 0.222;
    let inner_w = s * 0.038;
    let start_deg = 145.0f32;
    let max_sweep = 250.0f32;
    let cpu_sweep = max_sweep * cpu_f.max(0.03);
    let gpu_sweep = gpu_f.map(|g| max_sweep * g.max(0.03));

    // Memory pill geometry
    let mem_x0 = s * 0.17;
    let mem_w = s * 0.66;
    let mem_cy = s * 0.855;
    let mem_hh = s * 0.025;
    let mem_fill_w = (mem_w * mem_f).max(mem_hh * 2.0);

    // Top-right AI jewel
    let jewel_x = s * 0.815;
    let jewel_y = s * 0.185;
    let jewel_r = if ai_state >= 2 { s * 0.038 } else { s * 0.032 };
    let jewel_col = if ai_state >= 2 { VIOLET } else { MINT };

    // Downsample waveform history to <= 18 points
    let wave_x0 = s * 0.17;
    let wave_x1 = s * 0.83;
    let wave_y0 = s * 0.64;
    let wave_y1 = s * 0.79;
    let mut wave_pts: Vec<(f32, f32)> = Vec::new();
    if history.len() >= 2 {
        let drawn = history.len().min(18);
        let scale_max = history
            .iter()
            .copied()
            .fold(0.35f64, f64::max) as f32;
        for j in 0..drawn {
            let idx = (j * (history.len() - 1)) / (drawn - 1).max(1);
            let t = j as f32 / (drawn - 1).max(1) as f32;
            let x = wave_x0 + t * (wave_x1 - wave_x0);
            let norm = ((history[idx] as f32).clamp(0.0, 1.0) / scale_max).min(1.0);
            let y = wave_y1 - norm * (wave_y1 - wave_y0) * 0.86 - s * 0.01;
            wave_pts.push((x, y));
        }
    } else {
        for j in 0..=16 {
            let t = j as f32 / 16.0;
            let x = wave_x0 + t * (wave_x1 - wave_x0);
            let spike = (-((t - 0.55) * 10.0).powi(2)).exp();
            let y = (wave_y0 + wave_y1) * 0.5 - cpu_f.max(0.28) * (wave_y1 - wave_y0) * 0.65 * spike;
            wave_pts.push((x, y));
        }
    }

    // Prepare centered live CPU % text layout
    let pct_num = (cpu_f * 100.0).round() as u32;
    let label = format!("{pct_num}%");
    let chars: Vec<char> = label.chars().collect();
    let gw = if chars.len() >= 4 { s * 0.088 } else { s * 0.105 };
    let gh = if chars.len() >= 4 { s * 0.140 } else { s * 0.165 };
    let gap = s * 0.020;
    let total_tw = chars.len() as f32 * gw + (chars.len().saturating_sub(1)) as f32 * gap;
    let tx0 = dial_cx - total_tw * 0.5;
    let ty0 = dial_cy - gh * 0.50;
    let stroke_r = s * 0.0165;

    for py_i in 0..size {
        let py = py_i as f32 + 0.5;
        for px_i in 0..size {
            let px = px_i as f32 + 0.5;
            let idx = ((py_i * size + px_i) * 4) as usize;

            let sd_plate = sd_rounded_box(px, py, cx, cy, half, half, radius);
            if sd_plate > 2.0 {
                continue;
            }

            // 1. Obsidian Glass plate vertical gradient + top studio mint/violet sheen
            let plate_cov = 1.0 - smoothstep(-0.75, 0.75, sd_plate);
            if plate_cov > 0.001 {
                let fy = clamp01((py - pad) / (half * 2.0));
                let r = 0.118 * (1.0 - fy) + 0.026 * fy;
                let g = 0.160 * (1.0 - fy) + 0.038 * fy;
                let b = 0.236 * (1.0 - fy) + 0.062 * fy;
                blend_pixel(&mut buf, idx, Rgba(r, g, b, 1.0), plate_cov);

                // Top studio radial glow
                let gd = (px - cx).hypot(py - (pad + half * 0.25)) / (half * 1.45);
                if gd < 1.0 {
                    let ga = (1.0 - gd).powi(2) * 0.18 * plate_cov;
                    blend_pixel(&mut buf, idx, MINT, ga);
                }

                // Specular glass rim
                let rim_dist = (sd_plate + s * 0.012).abs();
                let rim_cov = (1.0 - smoothstep(0.0, s * 0.014, rim_dist)) * plate_cov;
                if rim_cov > 0.001 {
                    blend_pixel(&mut buf, idx, Rgba(1.0, 1.0, 1.0, 0.20), rim_cov);
                }
            }

            if sd_plate > 0.5 {
                continue;
            }

            // 2. Recessed arc tracks
            let d_out_track = dist_arc(px, py, dial_cx, dial_cy, outer_r, start_deg, max_sweep);
            let out_track_cov = 1.0 - smoothstep(outer_w * 0.5 - 0.75, outer_w * 0.5 + 0.75, d_out_track);
            if out_track_cov > 0.001 {
                blend_pixel(&mut buf, idx, Rgba(1.0, 1.0, 1.0, 0.095), out_track_cov);
            }

            let d_in_track = dist_arc(px, py, dial_cx, dial_cy, inner_r, start_deg, max_sweep);
            let in_track_cov = 1.0 - smoothstep(inner_w * 0.5 - 0.75, inner_w * 0.5 + 0.75, d_in_track);
            if in_track_cov > 0.001 {
                blend_pixel(&mut buf, idx, Rgba(1.0, 1.0, 1.0, 0.065), in_track_cov);
            }

            // 3. Active glowing CPU outer arc
            let d_cpu = dist_arc(px, py, dial_cx, dial_cy, outer_r, start_deg, cpu_sweep);
            if d_cpu < outer_w * 1.9 {
                let glow = (1.0 - smoothstep(outer_w * 0.4, outer_w * 1.9, d_cpu)) * 0.28;
                blend_pixel(&mut buf, idx, cpu_col, glow);
                let cov = 1.0 - smoothstep(outer_w * 0.5 - 0.75, outer_w * 0.5 + 0.75, d_cpu);
                blend_pixel(&mut buf, idx, cpu_col, cov);
            }

            // 4. Active glowing GPU inner arc
            if let Some(gs) = gpu_sweep {
                let d_gpu = dist_arc(px, py, dial_cx, dial_cy, inner_r, start_deg, gs);
                if d_gpu < inner_w * 1.9 {
                    let glow = (1.0 - smoothstep(inner_w * 0.4, inner_w * 1.9, d_gpu)) * 0.26;
                    blend_pixel(&mut buf, idx, VIOLET, glow);
                    let cov = 1.0 - smoothstep(inner_w * 0.5 - 0.75, inner_w * 0.5 + 0.75, d_gpu);
                    blend_pixel(&mut buf, idx, VIOLET, cov);
                }
            }

            // 5. Centered crisp live CPU % numeral
            if px >= tx0 - stroke_r * 2.0
                && px <= tx0 + total_tw + stroke_r * 2.0
                && py >= ty0 - stroke_r * 2.0
                && py <= ty0 + gh + stroke_r * 2.0
            {
                let mut best_d = 1e9f32;
                for (ci, &ch) in chars.iter().enumerate() {
                    let gx = tx0 + ci as f32 * (gw + gap);
                    if px < gx - stroke_r * 2.0 || px > gx + gw + stroke_r * 2.0 {
                        continue;
                    }
                    for &((ax, ay), (bx, by)) in glyph_segments(ch) {
                        let d = dist_segment(
                            px,
                            py,
                            gx + ax * gw,
                            ty0 + ay * gh,
                            gx + bx * gw,
                            ty0 + by * gh,
                        );
                        if d < best_d {
                            best_d = d;
                        }
                    }
                }
                if best_d < stroke_r + 1.2 {
                    let cov = 1.0 - smoothstep(stroke_r - 0.65, stroke_r + 0.65, best_d);
                    blend_pixel(&mut buf, idx, WHITE, cov);
                }
            }

            // 6. Live glowing waveform + gradient fill
            if px >= wave_x0 - s * 0.04 && px <= wave_x1 + s * 0.04 && py >= wave_y0 - s * 0.03 && py <= wave_y1 + s * 0.02 {
                let mut best_wd = 1e9f32;
                let mut wave_y_at_x = None;
                for seg in wave_pts.windows(2) {
                    let (ax, ay) = seg[0];
                    let (bx, by) = seg[1];
                    let d = dist_segment(px, py, ax, ay, bx, by);
                    if d < best_wd {
                        best_wd = d;
                    }
                    if px >= ax && px <= bx && (bx - ax) > 1e-4 {
                        let t = (px - ax) / (bx - ax);
                        wave_y_at_x = Some(ay + t * (by - ay));
                    }
                }
                if let Some(wy) = wave_y_at_x {
                    if py >= wy && py <= wave_y1 {
                        let frac = 1.0 - clamp01((py - wy) / (wave_y1 - wy).max(1.0));
                        blend_pixel(&mut buf, idx, cpu_col, frac * 0.30);
                    }
                }
                let lw = s * 0.013;
                if best_wd < lw * 2.4 {
                    let glow = (1.0 - smoothstep(lw * 0.5, lw * 2.4, best_wd)) * 0.25;
                    blend_pixel(&mut buf, idx, cpu_col, glow);
                    let cov = 1.0 - smoothstep(lw - 0.6, lw + 0.6, best_wd);
                    blend_pixel(&mut buf, idx, cpu_col, cov);
                }
                if let Some(&(lx, ly)) = wave_pts.last() {
                    let td = (px - lx).hypot(py - ly);
                    let tr = s * 0.022;
                    if td < tr + 1.0 {
                        let cov = 1.0 - smoothstep(tr - 0.7, tr + 0.7, td);
                        blend_pixel(&mut buf, idx, cpu_col, cov);
                    }
                }
            }

            // 7. Bottom Memory pill track + fill
            let sd_mt = sd_rounded_box(px, py, mem_x0 + mem_w * 0.5, mem_cy, mem_w * 0.5, mem_hh, mem_hh);
            if sd_mt < 1.0 {
                let cov = 1.0 - smoothstep(-0.6, 0.6, sd_mt);
                blend_pixel(&mut buf, idx, Rgba(1.0, 1.0, 1.0, 0.10), cov);
                let sd_mf = sd_rounded_box(
                    px,
                    py,
                    mem_x0 + mem_fill_w * 0.5,
                    mem_cy,
                    mem_fill_w * 0.5,
                    mem_hh,
                    mem_hh,
                );
                if sd_mf < 1.0 {
                    let fcov = 1.0 - smoothstep(-0.6, 0.6, sd_mf);
                    blend_pixel(&mut buf, idx, mem_col, fcov);
                }
            }

            // 8. Top-right AI engine status jewel
            if ai_state > 0 {
                let jd = (px - jewel_x).hypot(py - jewel_y);
                if jd < jewel_r * 2.6 {
                    let glow = (1.0 - smoothstep(jewel_r * 0.6, jewel_r * 2.6, jd)) * 0.42;
                    blend_pixel(&mut buf, idx, jewel_col, glow);
                    let cov = 1.0 - smoothstep(jewel_r - 0.7, jewel_r + 0.7, jd);
                    blend_pixel(&mut buf, idx, jewel_col, cov);
                }
            }
        }
    }

    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_non_empty_live_windows_icon_rgba() {
        let hist = [0.15, 0.20, 0.24, 0.19, 0.28, 0.24];
        let rgba = render_live_icon(128, 0.24, Some(0.54), 0.44, 1, &hist);
        assert_eq!(rgba.len(), 128 * 128 * 4);
        // Center pixel must be opaque (part of the obsidian plate)
        let center_a = rgba[((64 * 128 + 64) * 4) + 3];
        assert_eq!(center_a, 255);
        // Corner pixel outside squircle must be transparent
        assert_eq!(rgba[3], 0);
    }
}
