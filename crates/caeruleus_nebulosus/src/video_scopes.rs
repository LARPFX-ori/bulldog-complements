//! **Bulldog Video Scopes** — Real-time RGB Histogram, Luma Waveform, and RGB Parade overlay.
//!
//! Analyzes the linear source frame in bounded subsampled passes, converts samples to
//! perceptual Rec.709 `[0.0..1.0]` scale, and renders a crisp diagnostic scope widget
//! with optional 25% IRE graticule lines directly over the video frame.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Video Scopes utility.
pub const VIDEO_SCOPES_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.video_scopes";

const HIST_BINS: usize = 64;
const WF_COLS: usize = 64;
const WF_ROWS: usize = 32;

/// Real-time on-screen RGB Histogram, Luma Waveform, and RGB Parade overlay.
#[derive(Debug, Default)]
pub struct VideoScopesEffect;

#[inline]
fn linear_to_scope_norm(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    safe_clamp_f32(v.powf(1.0 / 2.2), 0.0, 1.0)
}

#[inline]
fn to_bin(val: f32, bins: usize) -> usize {
    let idx = (safe_clamp_f32(val, 0.0, 1.0) * ((bins - 1) as f32)).round() as usize;
    idx.min(bins - 1)
}

struct ScopeTelemetry {
    hist_r: [f32; HIST_BINS],
    hist_g: [f32; HIST_BINS],
    hist_b: [f32; HIST_BINS],
    wf_r: Vec<f32>,
    wf_g: Vec<f32>,
    wf_b: Vec<f32>,
    wf_y: Vec<f32>,
}

fn build_telemetry(src: &LinearFrame, scope_type: usize) -> ScopeTelemetry {
    let mut hist_r = [0.0_f32; HIST_BINS];
    let mut hist_g = [0.0_f32; HIST_BINS];
    let mut hist_b = [0.0_f32; HIST_BINS];
    let grid_len = WF_COLS * WF_ROWS;
    let mut wf_r = vec![0.0_f32; if scope_type == 2 { grid_len } else { 0 }];
    let mut wf_g = vec![0.0_f32; if scope_type == 2 { grid_len } else { 0 }];
    let mut wf_b = vec![0.0_f32; if scope_type == 2 { grid_len } else { 0 }];
    let mut wf_y = vec![0.0_f32; if scope_type == 1 { grid_len } else { 0 }];

    let w = src.width();
    let h = src.height();
    if w == 0 || h == 0 {
        return ScopeTelemetry {
            hist_r,
            hist_g,
            hist_b,
            wf_r,
            wf_g,
            wf_b,
            wf_y,
        };
    }

    let step_x = (w / 96).max(1);
    let step_y = (h / 64).max(1);
    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let p = src.get_pixel_clamped(x as i32, y as i32).sanitized();
            if p.a > 1e-4 {
                let sr = linear_to_scope_norm(p.r);
                let sg = linear_to_scope_norm(p.g);
                let sb = linear_to_scope_norm(p.b);
                match scope_type {
                    0 => {
                        if let Some(s) = hist_r.get_mut(to_bin(sr, HIST_BINS)) {
                            *s += 1.0;
                        }
                        if let Some(s) = hist_g.get_mut(to_bin(sg, HIST_BINS)) {
                            *s += 1.0;
                        }
                        if let Some(s) = hist_b.get_mut(to_bin(sb, HIST_BINS)) {
                            *s += 1.0;
                        }
                    }
                    1 => {
                        let sy = linear_to_scope_norm(p.luma_rec709());
                        let col = ((x as usize) * WF_COLS / (w as usize)).min(WF_COLS - 1);
                        let row = to_bin(sy, WF_ROWS);
                        if let Some(s) = wf_y.get_mut(row * WF_COLS + col) {
                            *s += 1.0;
                        }
                    }
                    _ => {
                        let col = ((x as usize) * WF_COLS / (w as usize)).min(WF_COLS - 1);
                        let rr = to_bin(sr, WF_ROWS);
                        let rg = to_bin(sg, WF_ROWS);
                        let rb = to_bin(sb, WF_ROWS);
                        if let Some(s) = wf_r.get_mut(rr * WF_COLS + col) {
                            *s += 1.0;
                        }
                        if let Some(s) = wf_g.get_mut(rg * WF_COLS + col) {
                            *s += 1.0;
                        }
                        if let Some(s) = wf_b.get_mut(rb * WF_COLS + col) {
                            *s += 1.0;
                        }
                    }
                }
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    // Normalize histograms & waveform grids using soft log/sqrt compression for legibility.
    let norm_slice = |slice: &mut [f32]| {
        let peak = slice.iter().copied().fold(0.0_f32, f32::max);
        if peak > 1e-6 {
            let inv = 1.0 / peak;
            for v in slice.iter_mut() {
                *v = (*v * inv).sqrt();
            }
        }
    };
    norm_slice(&mut hist_r);
    norm_slice(&mut hist_g);
    norm_slice(&mut hist_b);
    norm_slice(&mut wf_y);
    norm_slice(&mut wf_r);
    norm_slice(&mut wf_g);
    norm_slice(&mut wf_b);

    ScopeTelemetry {
        hist_r,
        hist_g,
        hist_b,
        wf_r,
        wf_g,
        wf_b,
        wf_y,
    }
}

#[inline]
fn sample_grid(grid: &[f32], sx: f32, sy: f32) -> f32 {
    if grid.len() < WF_COLS * WF_ROWS {
        return 0.0;
    }
    let gx = safe_clamp_f32(sx, 0.0, 1.0) * ((WF_COLS - 1) as f32);
    let gy = safe_clamp_f32(sy, 0.0, 1.0) * ((WF_ROWS - 1) as f32);
    let x0 = (gx.floor() as usize).min(WF_COLS - 1);
    let y0 = (gy.floor() as usize).min(WF_ROWS - 1);
    let x1 = (x0 + 1).min(WF_COLS - 1);
    let y1 = (y0 + 1).min(WF_ROWS - 1);
    let tx = gx - (x0 as f32);
    let ty = gy - (y0 as f32);

    let v00 = grid.get(y0 * WF_COLS + x0).copied().unwrap_or(0.0);
    let v10 = grid.get(y0 * WF_COLS + x1).copied().unwrap_or(0.0);
    let v01 = grid.get(y1 * WF_COLS + x0).copied().unwrap_or(0.0);
    let v11 = grid.get(y1 * WF_COLS + x1).copied().unwrap_or(0.0);
    let top = v00 + (v10 - v00) * tx;
    let bot = v01 + (v11 - v01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn sample_hist(bins: &[f32; HIST_BINS], sx: f32) -> f32 {
    let gx = safe_clamp_f32(sx, 0.0, 1.0) * ((HIST_BINS - 1) as f32);
    let x0 = (gx.floor() as usize).min(HIST_BINS - 1);
    let x1 = (x0 + 1).min(HIST_BINS - 1);
    let tx = gx - (x0 as f32);
    let v0 = bins.get(x0).copied().unwrap_or(0.0);
    let v1 = bins.get(x1).copied().unwrap_or(0.0);
    v0 + (v1 - v0) * tx
}

impl EffectPlugin for VideoScopesEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: VIDEO_SCOPES_ID.to_owned(),
            label: "Bulldog Video Scopes".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Real-time on-screen RGB Histogram, Luma Waveform, and RGB Parade diagnostic overlay with IRE graticule lines."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "scope_type",
                    "Scope Mode",
                    "Color diagnostic instrument rendered over the frame",
                    0,
                    &["RGB Histogram", "Luma Waveform", "RGB Parade"],
                ),
                ParamDescriptor::choice(
                    "corner",
                    "Placement",
                    "Screen corner or full-frame scope placement",
                    0,
                    &[
                        "Bottom Right",
                        "Bottom Left",
                        "Top Right",
                        "Top Left",
                        "Full Overlay",
                    ],
                ),
                ParamDescriptor::double(
                    "size",
                    "Widget Size",
                    "Normalized width of the scope widget when placed in a corner",
                    0.38,
                    0.15,
                    0.85,
                ),
                ParamDescriptor::double(
                    "trace_gain",
                    "Trace Brightness",
                    "Intensity multiplier for waveform and parade traces",
                    1.4,
                    0.2,
                    4.0,
                ),
                ParamDescriptor::double(
                    "plate_opacity",
                    "Background Opacity",
                    "Opacity of the dark scope backing box",
                    0.78,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "show_graticule",
                    "IRE Graticule",
                    "Draw 25%, 50%, 75% IRE reference grid lines and frame border",
                    true,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Overall overlay opacity (0.0 = bypass)",
                    0.92,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.92, 0.0, 1.0);
        if opacity <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };

        let opacity = params.get_double("opacity", 0.92, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let scope_type = params.get_choice("scope_type", 0, 3);
        let corner = params.get_choice("corner", 0, 5);
        let size = params.get_double("size", 0.38, 0.15, 0.85) as f32;
        let trace_gain = params.get_double("trace_gain", 1.4, 0.2, 4.0) as f32;
        let plate_opacity = params.get_double("plate_opacity", 0.78, 0.0, 1.0) as f32;
        let show_graticule = params.get_bool("show_graticule", true);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let telemetry = build_telemetry(src, scope_type);

        // Determine normalized widget rectangle `[x0..x1] x [y0..y1]`.
        let margin = 0.035_f32;
        let box_w = if corner == 4 { 0.90 } else { size };
        let box_h = if corner == 4 {
            0.84
        } else {
            (size * 0.62).clamp(0.14, 0.68)
        };
        let (x0, y0) = match corner {
            0 => (1.0 - margin - box_w, margin),
            1 => (margin, margin),
            2 => (1.0 - margin - box_w, 1.0 - margin - box_h),
            3 => (margin, 1.0 - margin - box_h),
            _ => (0.5 - box_w * 0.5, 0.5 - box_h * 0.5),
        };
        let x1 = x0 + box_w;
        let y1 = y0 + box_h;

        let inv_w = safe_div_f32(1.0, width as f32, 0.0);
        let inv_h = safe_div_f32(1.0, height as f32, 0.0);
        let inv_bw = safe_div_f32(1.0, box_w, 1.0);
        let inv_bh = safe_div_f32(1.0, box_h, 1.0);
        let line_th_x = (inv_w * 1.4 * inv_bw).max(0.005);
        let line_th_y = (inv_h * 1.4 * inv_bh).max(0.008);

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            if v < y0 || v > y1 {
                for (sp, dst) in src_row.iter().zip(out_row.iter_mut()) {
                    let base = sp.sanitized();
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                }
                return;
            }

            let sy = safe_clamp_f32((v - y0) * inv_bh, 0.0, 1.0);

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                if u < x0 || u > x1 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                let sx = safe_clamp_f32((u - x0) * inv_bw, 0.0, 1.0);

                // Dark scope plate + optional IRE graticule lines.
                let mut sr = 0.02_f32;
                let mut sg = 0.025_f32;
                let mut sb = 0.035_f32;
                let mut sa = plate_opacity;

                if show_graticule {
                    let on_border = sx <= line_th_x
                        || sx >= 1.0 - line_th_x
                        || sy <= line_th_y
                        || sy >= 1.0 - line_th_y;
                    let on_ire = (sy - 0.25).abs() <= line_th_y * 0.7
                        || (sy - 0.50).abs() <= line_th_y * 0.7
                        || (sy - 0.75).abs() <= line_th_y * 0.7;
                    let on_div = scope_type == 2
                        && ((sx - 1.0 / 3.0).abs() <= line_th_x * 0.7
                            || (sx - 2.0 / 3.0).abs() <= line_th_x * 0.7);
                    if on_border {
                        sr = 0.35;
                        sg = 0.42;
                        sb = 0.52;
                        sa = sa.max(0.85);
                    } else if on_ire || on_div {
                        sr += 0.12;
                        sg += 0.14;
                        sb += 0.18;
                        sa = sa.max(0.5);
                    }
                }

                match scope_type {
                    // RGB Histogram: overlapping translucent R, G, B filled curves.
                    0 => {
                        let hr = sample_hist(&telemetry.hist_r, sx);
                        let hg = sample_hist(&telemetry.hist_g, sx);
                        let hb = sample_hist(&telemetry.hist_b, sx);
                        if sy <= hr {
                            sr += 0.78 * trace_gain.min(1.8);
                            sa = sa.max(0.85);
                        }
                        if sy <= hg {
                            sg += 0.78 * trace_gain.min(1.8);
                            sa = sa.max(0.85);
                        }
                        if sy <= hb {
                            sb += 0.85 * trace_gain.min(1.8);
                            sa = sa.max(0.85);
                        }
                    }
                    // Luma Waveform: glowing green-cyan oscilloscope phosphor trace.
                    1 => {
                        let w_val = (sample_grid(&telemetry.wf_y, sx, sy) * trace_gain).min(2.0);
                        if w_val > 0.02 {
                            sr += w_val * 0.25;
                            sg += w_val * 0.95;
                            sb += w_val * 0.65;
                            sa = sa.max(safe_clamp_f32(w_val, 0.0, 1.0));
                        }
                    }
                    // RGB Parade: side-by-side Red, Green, Blue waveforms.
                    _ => {
                        if sx < 1.0 / 3.0 {
                            let val =
                                (sample_grid(&telemetry.wf_r, sx * 3.0, sy) * trace_gain).min(2.0);
                            sr += val * 1.05;
                            sg += val * 0.18;
                            sb += val * 0.12;
                            sa = sa.max(safe_clamp_f32(val, 0.0, 1.0));
                        } else if sx < 2.0 / 3.0 {
                            let val = (sample_grid(&telemetry.wf_g, (sx - 1.0 / 3.0) * 3.0, sy)
                                * trace_gain)
                                .min(2.0);
                            sr += val * 0.15;
                            sg += val * 1.05;
                            sb += val * 0.2;
                            sa = sa.max(safe_clamp_f32(val, 0.0, 1.0));
                        } else {
                            let val = (sample_grid(&telemetry.wf_b, (sx - 2.0 / 3.0) * 3.0, sy)
                                * trace_gain)
                                .min(2.0);
                            sr += val * 0.18;
                            sg += val * 0.35;
                            sb += val * 1.1;
                            sa = sa.max(safe_clamp_f32(val, 0.0, 1.0));
                        }
                    }
                }

                let eff_a = safe_clamp_f32(sa * opacity, 0.0, 1.0);
                let inv_a = 1.0 - eff_a;
                let out_a = safe_clamp_f32(eff_a + base.a * inv_a, 0.0, 1.0);
                *dst = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(
                        base.r * inv_a + sr * eff_a,
                        base.g * inv_a + sg * eff_a,
                        base.b * inv_a + sb * eff_a,
                        out_a,
                    )
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    fn mk_ctx(w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn video_scopes_renders_all_three_modes_and_respects_identity() {
        let effect = VideoScopesEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (96u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Horizontal color ramp so histogram, waveform, and parade have clear structure.
        for y in 0..h {
            for x in 0..w {
                let t = (x as f32) / (w as f32);
                src.set_pixel(x, y, Rgba32F::new(t, 0.5, 1.0 - t, 1.0));
            }
        }
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        for mode in 0..3 {
            let mut params = ParamSet::defaults_from(&effect.descriptor().params);
            params.insert("scope_type", ParamValue::Choice(mode));
            params.insert("corner", ParamValue::Choice(0)); // Bottom Right
            let mut out = pool.acquire(1, 1).unwrap();
            effect
                .render(&inputs, &mut out, &params, &mk_ctx(w, h), &mut pool)
                .unwrap();

            // Top-left outside widget stays identical to source; widget box modifies bottom-right.
            assert_eq!(out.get_pixel(2, h - 2), src.get_pixel(2, h - 2));
            assert_ne!(out, src, "scope mode {mode} must draw widget overlay");
        }
    }
}
