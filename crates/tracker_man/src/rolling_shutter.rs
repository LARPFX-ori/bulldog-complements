//! **Bulldog Rolling Shutter** — CMOS rolling-shutter skew and wobble corrector.
//!
//! Undoes horizontal line-by-line skew and vertical stretch caused by CMOS sensor readout
//! during fast pans or vibration, either manually via `manual_skew` or automatically by
//! estimating frame-to-frame camera velocity across `[t - 1, t + 1]`.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

use crate::planar_tracker::estimate_planar_homography;

/// OpenFX identifier for the TrackerMan Rolling Shutter corrector.
pub const ROLLING_SHUTTER_ID: &str = "br.com.bulldog.complements.tracker_man.rolling_shutter";

/// Maximum horizontal/vertical normalized skew shift permitted at frame edges.
const MAX_SKEW_UV: f32 = 0.25;

/// CMOS rolling-shutter skew and jello corrector.
#[derive(Debug, Default)]
pub struct RollingShutterEffect;

#[inline]
fn mirror_unit(mut v: f32) -> f32 {
    if !v.is_finite() {
        return 0.5;
    }
    v = v.rem_euclid(2.0);
    if v > 1.0 { 2.0 - v } else { v }
}

impl EffectPlugin for RollingShutterEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ROLLING_SHUTTER_ID.to_owned(),
            label: "Bulldog Rolling Shutter".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Corrects CMOS rolling-shutter slant and wobble using automatic temporal pan velocity estimation or manual scanline skew with border auto-zoom."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Correction Mode",
                    "Estimate skew automatically from neighbor frames or apply manual scanline skew",
                    0,
                    &["Auto Temporal", "Manual Skew"],
                ),
                ParamDescriptor::double(
                    "readout_fraction",
                    "Sensor Readout Ratio",
                    "Fraction of frame duration spent scanning top-to-bottom (typical CMOS: 0.4 to 0.9)",
                    0.65,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "manual_skew",
                    "Manual Horizontal Skew",
                    "Direct horizontal slant offset between top and bottom scanlines (Manual mode)",
                    0.0,
                    -0.25,
                    0.25,
                ),
                ParamDescriptor::choice(
                    "scan_direction",
                    "Scan Direction",
                    "Sensor readout scan order",
                    0,
                    &["Top to Bottom", "Bottom to Top"],
                ),
                ParamDescriptor::choice(
                    "border_mode",
                    "Border Handling",
                    "How slanted frame edges are filled after unskewing",
                    0,
                    &["Auto-Zoom", "Mirror Edges", "Clamp Edges", "Transparent"],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original frame (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, frame_time: f64) -> Vec<f64> {
        let mode = params.get_choice("mode", 0, 2);
        let readout = params.get_double("readout_fraction", 0.65, 0.0, 1.5);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mode != 0 || readout <= 1e-6 || mix <= 1e-6 {
            return Vec::new();
        }
        let t = sanitize_f64(frame_time, 0.0);
        vec![t - 1.0, t + 1.0]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let mode = params.get_choice("mode", 0, 2);
        if mode == 0 {
            let readout = params.get_double("readout_fraction", 0.65, 0.0, 1.5);
            if readout <= 1e-6 {
                return Some(IdentityClip::Source);
            }
        } else {
            let skew = params.get_double("manual_skew", 0.0, -0.25, 0.25);
            if skew.abs() <= 1e-6 {
                return Some(IdentityClip::Source);
            }
        }
        None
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

        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            output.resize_clear(width, height)?;
            return Ok(());
        }

        let mode = params.get_choice("mode", 0, 2);
        let readout = params.get_double("readout_fraction", 0.65, 0.0, 1.5) as f32;
        let manual_skew = params.get_double("manual_skew", 0.0, -0.25, 0.25) as f32;
        let scan_dir = params.get_choice("scan_direction", 0, 2);
        let border_mode = params.get_choice("border_mode", 0, 4);
        let dir_sign = if scan_dir == 1 { -1.0_f32 } else { 1.0_f32 };

        // Determine per-frame `(skew_x, skew_y)` across full frame height `v in [0..1]`.
        let (skew_x, skew_y) = if mode == 1 {
            (
                safe_clamp_f32(manual_skew * dir_sign, -MAX_SKEW_UV, MAX_SKEW_UV),
                0.0_f32,
            )
        } else {
            if readout <= 1e-6 {
                return output.copy_from(src);
            }
            let t = sanitize_f64(ctx.frame_time, 0.0);
            let ref_quad = [[0.15_f32, 0.15], [0.85, 0.15], [0.85, 0.85], [0.15, 0.85]];
            let mut vel_x = 0.0_f32;
            let mut vel_y = 0.0_f32;
            let mut count = 0.0_f32;

            // Motion from `t -> t + 1` gives forward velocity `+v`.
            if let Some(next_f) = inputs.temporal_frame(t + 1.0, 0.45) {
                if let Some(h_next) = estimate_planar_homography(src, next_f, ref_quad, 0, 0.08, 8)
                {
                    if let Some((cx, cy)) = h_next.map_point(0.5, 0.5) {
                        let dx = cx - 0.5;
                        let dy = cy - 0.5;
                        if dx.is_finite() && dy.is_finite() && dx.hypot(dy) <= 0.15 {
                            vel_x += dx;
                            vel_y += dy;
                            count += 1.0;
                        }
                    }
                }
            }
            // Motion from `t -> t - 1` gives backward velocity `-v`, so negate it.
            if let Some(prev_f) = inputs.temporal_frame(t - 1.0, 0.45) {
                if let Some(h_prev) = estimate_planar_homography(src, prev_f, ref_quad, 0, 0.08, 8)
                {
                    if let Some((cx, cy)) = h_prev.map_point(0.5, 0.5) {
                        let dx = -(cx - 0.5);
                        let dy = -(cy - 0.5);
                        if dx.is_finite() && dy.is_finite() && dx.hypot(dy) <= 0.15 {
                            vel_x += dx;
                            vel_y += dy;
                            count += 1.0;
                        }
                    }
                }
            }

            if count <= 0.5 {
                return output.copy_from(src);
            }
            let avg_vx = vel_x / count;
            let avg_vy = vel_y / count;
            (
                safe_clamp_f32(avg_vx * readout * dir_sign, -MAX_SKEW_UV, MAX_SKEW_UV),
                safe_clamp_f32(avg_vy * readout * dir_sign * 0.5, -0.12, 0.12),
            )
        };

        if skew_x.abs() <= 1e-6 && skew_y.abs() <= 1e-6 {
            return output.copy_from(src);
        }

        // Compute minimal auto-zoom factor keeping all slanted corners inside `[0, 1]^2`.
        let zoom = if border_mode == 0 {
            let zx = safe_div_f32(0.5, (0.5 - skew_x.abs() * 0.5).max(0.1), 1.0);
            let zy = safe_div_f32(0.5, (0.5 - skew_y.abs() * 0.5).max(0.1), 1.0);
            safe_clamp_f32(zx.max(zy), 1.0, 1.8)
        } else {
            1.0
        };
        let inv_zoom = safe_div_f32(1.0, zoom, 1.0);

        output.resize_clear(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 0.0);
        let inv_h = safe_div_f32(1.0, height as f32, 0.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            // Bottom-up OFX rows: `v = 1` is top of frame, `v = 0` is bottom.
            // Row offset centered at mid-scanline `v = 0.5`.
            let scan_offset = 0.5 - v;
            let sv_zoomed = 0.5 + (v - 0.5) * inv_zoom;
            let sv = sv_zoomed + scan_offset * skew_y;
            let row_dx = scan_offset * skew_x;

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();
                let su_zoomed = 0.5 + (u - 0.5) * inv_zoom;
                let su = su_zoomed + row_dx;

                let warped = match border_mode {
                    0 | 2 => src.sample_bilinear(su, sv, true).sanitized(),
                    1 => src
                        .sample_bilinear(mirror_unit(su), mirror_unit(sv), true)
                        .sanitized(),
                    _ => {
                        if (0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv) {
                            src.sample_bilinear(su, sv, false).sanitized()
                        } else {
                            Rgba32F::TRANSPARENT
                        }
                    }
                };

                let out_a = safe_clamp_f32(base.a + (warped.a - base.a) * mix, 0.0, 1.0);
                *dst = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(
                        base.r + (warped.r - base.r) * mix,
                        base.g + (warped.g - base.g) * mix,
                        base.b + (warped.b - base.b) * mix,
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
            frame_time: 10.0,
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
    fn rolling_shutter_straightens_slanted_vertical_pole_and_respects_identity() {
        let effect = RollingShutterEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("readout_fraction", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));
        assert!(effect.frames_needed(&id_p, 10.0).is_empty());

        let (w, h) = (64u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Slanted white vertical pole: x_center(v) = 0.5 + (0.5 - v) * 0.16.
        for y in 0..h {
            let v = (y as f32 + 0.5) / h as f32;
            let pole_u = 0.5 + (0.5 - v) * 0.16;
            for x in 0..w {
                let u = (x as f32 + 0.5) / w as f32;
                let px = if (u - pole_u).abs() < 0.04 {
                    Rgba32F::WHITE
                } else {
                    Rgba32F::BLACK
                };
                src.set_pixel(x, y, px);
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("mode", ParamValue::Choice(1)); // Manual Skew
        params.insert("manual_skew", ParamValue::Double(0.16));
        params.insert("border_mode", ParamValue::Choice(1)); // Mirror (no zoom scale change)

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &params,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();

        // After correction, pole center sits vertically at x = 32 across bottom, middle, and top rows.
        assert!(out.get_pixel(32, 8).unwrap().r > 0.85);
        assert!(out.get_pixel(32, 32).unwrap().r > 0.85);
        assert!(out.get_pixel(32, 56).unwrap().r > 0.85);
    }
}
