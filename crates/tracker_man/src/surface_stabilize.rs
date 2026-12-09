//! **Bulldog Surface Stabilize** — Dedicated temporal camera and handheld shake stabilizer.
//!
//! Analyzes a symmetric window of neighbor frames `[t - r .. t + r]` via inverse-compositional
//! Lucas-Kanade alignment (`estimate_planar_homography`), computes a zero-phase Gaussian
//! low-pass motion correction (preserving intentional pans while cancelling high-frequency
//! translation and roll jitter), and fills shifted edges via Auto-Zoom, Mirror, Clamp, or
//! Transparency.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

use crate::planar_tracker::estimate_planar_homography;

/// OpenFX identifier for the TrackerMan Surface Stabilize temporal plugin.
pub const SURFACE_STABILIZE_ID: &str = "br.com.bulldog.complements.tracker_man.surface_stabilize";

/// Symmetric temporal radius cap (`radius = 4` => 8 neighbor frames <= `MAX_TEMPORAL_FRAMES`).
const MAX_WINDOW_RADIUS: i32 = 4;

/// Maximum per-axis normalized correction allowed to prevent wild jumps across hard cuts.
const MAX_CORRECTION_SHIFT: f32 = 0.22;

/// Maximum roll correction in radians (~12 degrees).
const MAX_CORRECTION_ROT_RAD: f32 = 0.21;

/// Dedicated temporal handheld/surface camera stabilizer.
#[derive(Debug, Default)]
pub struct SurfaceStabilizeEffect;

#[inline]
fn mirror_unit(mut v: f32) -> f32 {
    if !v.is_finite() {
        return 0.5;
    }
    v = v.rem_euclid(2.0);
    if v > 1.0 { 2.0 - v } else { v }
}

/// Computes the minimum uniform zoom factor >= 1.0 around `(0.5, 0.5)` so that every
/// output corner maps inside `[0, 1]^2` under inverse rotation `-rot` and shift `(sx, sy)`.
#[inline]
fn compute_auto_zoom(shift_x: f32, shift_y: f32, rot_rad: f32) -> f32 {
    let cos_r = rot_rad.cos();
    let sin_r = rot_rad.sin();
    let corners = [(-0.5_f32, -0.5_f32), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)];
    let mut needed = 1.0_f32;
    let avail_x = (0.5 - shift_x.abs()).max(0.08);
    let avail_y = (0.5 - shift_y.abs()).max(0.08);
    for (cx, cy) in corners {
        let rx = (cx * cos_r - cy * sin_r).abs();
        let ry = (cx * sin_r + cy * cos_r).abs();
        let zx = safe_div_f32(rx, avail_x, 1.0);
        let zy = safe_div_f32(ry, avail_y, 1.0);
        needed = needed.max(zx).max(zy);
    }
    safe_clamp_f32(needed, 1.0, 2.0)
}

impl EffectPlugin for SurfaceStabilizeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SURFACE_STABILIZE_ID.to_owned(),
            label: "Bulldog Surface Stabilize".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Temporal camera and surface stabilizer that dampens translation and roll jitter across a symmetric frame window with auto-zoom or edge reflection."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "window_radius",
                    "Smoothing Window",
                    "Neighbor frames analyzed on each side of the current frame (1 to 4)",
                    2,
                    1,
                    MAX_WINDOW_RADIUS,
                ),
                ParamDescriptor::double(
                    "smoothness",
                    "Smoothness",
                    "Fraction of estimated camera jitter removed (0.0 = bypass, 1.0 = full lock)",
                    0.85,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "motion_mode",
                    "Motion Model",
                    "Degrees of freedom stabilized per frame",
                    1,
                    &["Translation Only", "Translation + Rotation"],
                ),
                ParamDescriptor::double(
                    "search_radius",
                    "Search Radius",
                    "Maximum normalized frame-to-frame motion search radius",
                    0.06,
                    0.01,
                    0.20,
                ),
                ParamDescriptor::choice(
                    "border_mode",
                    "Border Handling",
                    "How exposed frame edges are handled after stabilization warp",
                    0,
                    &["Auto-Zoom", "Mirror Edges", "Clamp Edges", "Transparent"],
                ),
                ParamDescriptor::double(
                    "zoom_margin",
                    "Auto-Zoom Margin",
                    "Extra safety crop multiplier applied in Auto-Zoom mode",
                    1.0,
                    1.0,
                    1.5,
                ),
            ],
        }
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, frame_time: f64) -> Vec<f64> {
        let smoothness = params.get_double("smoothness", 0.85, 0.0, 1.0);
        if smoothness <= 1e-6 {
            return Vec::new();
        }
        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let t = sanitize_f64(frame_time, 0.0);
        let mut needed = Vec::with_capacity((radius as usize) * 2);
        for d in -radius..=radius {
            if d != 0 {
                needed.push(t + f64::from(d));
            }
        }
        needed
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let smoothness = params.get_double("smoothness", 0.85, 0.0, 1.0);
        let border_mode = params.get_choice("border_mode", 0, 4);
        let zoom_margin = params.get_double("zoom_margin", 1.0, 1.0, 1.5);
        if smoothness <= 1e-6 && (border_mode != 0 || (zoom_margin - 1.0).abs() <= 1e-6) {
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

        let smoothness = params.get_double("smoothness", 0.85, 0.0, 1.0) as f32;
        let border_mode = params.get_choice("border_mode", 0, 4);
        let zoom_margin = params.get_double("zoom_margin", 1.0, 1.0, 1.5) as f32;
        if smoothness <= 1e-6 && (border_mode != 0 || (zoom_margin - 1.0).abs() <= 1e-6) {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            output.resize_clear(width, height)?;
            return Ok(());
        }

        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let motion_mode = params.get_choice("motion_mode", 1, 2);
        let search_radius = params.get_double("search_radius", 0.06, 0.01, 0.20) as f32;
        let t = sanitize_f64(ctx.frame_time, 0.0);

        // Central 72% interior patch avoids black letterbox/border artifacts during alignment.
        let ref_quad = [[0.14_f32, 0.14], [0.86, 0.14], [0.86, 0.86], [0.14, 0.86]];
        let lk_model = if motion_mode == 1 { 1usize } else { 0usize };
        let sigma = (radius as f32).max(1.0) * 0.75;
        let outlier_limit = (search_radius * 1.65).max(0.04);

        let mut acc_dx = 0.0_f32;
        let mut acc_dy = 0.0_f32;
        let mut acc_rot = 0.0_f32;
        let mut acc_w = 0.0_f32;

        if smoothness > 1e-6 {
            for d in -radius..=radius {
                if d == 0 {
                    continue;
                }
                if ctx.abort.is_aborted() {
                    return Err(CoreError::Aborted);
                }
                let Some(nb) = inputs.temporal_frame(t + f64::from(d), 0.45) else {
                    continue;
                };
                if nb.width() == 0 || nb.height() == 0 {
                    continue;
                }
                let Some(h_mat) =
                    estimate_planar_homography(src, nb, ref_quad, lk_model, search_radius, 8)
                else {
                    continue;
                };
                let Some((cx, cy)) = h_mat.map_point(0.5, 0.5) else {
                    continue;
                };
                let dx = cx - 0.5;
                let dy = cy - 0.5;
                if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) > outlier_limit {
                    continue;
                }

                let rot = if motion_mode == 1 {
                    if let Some((px, py)) = h_mat.map_point(0.7, 0.5) {
                        let vx = px - cx;
                        let vy = py - cy;
                        if vx.is_finite() && vy.is_finite() && vx.hypot(vy) > 0.05 {
                            safe_clamp_f32(
                                vy.atan2(vx),
                                -MAX_CORRECTION_ROT_RAD,
                                MAX_CORRECTION_ROT_RAD,
                            )
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };

                let df = d as f32;
                let w = (-(df * df) / (2.0 * sigma * sigma)).exp();
                acc_dx += dx * w;
                acc_dy += dy * w;
                acc_rot += rot * w;
                acc_w += w;
            }
        }

        // Mean relative displacement from current frame to symmetric neighbor average.
        // Sampling source at `(u - mean_dx, v - mean_dy)` with inverse rotation `-mean_rot`
        // aligns the current frame smoothly onto the low-pass filtered trajectory.
        let (corr_dx, corr_dy, corr_rot) = if acc_w > 1e-6 {
            let inv_w = safe_div_f32(1.0, acc_w, 0.0);
            (
                safe_clamp_f32(
                    acc_dx * inv_w * smoothness,
                    -MAX_CORRECTION_SHIFT,
                    MAX_CORRECTION_SHIFT,
                ),
                safe_clamp_f32(
                    acc_dy * inv_w * smoothness,
                    -MAX_CORRECTION_SHIFT,
                    MAX_CORRECTION_SHIFT,
                ),
                safe_clamp_f32(
                    acc_rot * inv_w * smoothness,
                    -MAX_CORRECTION_ROT_RAD,
                    MAX_CORRECTION_ROT_RAD,
                ),
            )
        } else {
            (0.0, 0.0, 0.0)
        };

        let sample_shift_x = -corr_dx;
        let sample_shift_y = -corr_dy;
        let sample_rot = -corr_rot;

        let zoom = if border_mode == 0 {
            let auto_z = compute_auto_zoom(sample_shift_x, sample_shift_y, sample_rot);
            safe_clamp_f32(auto_z * zoom_margin, 1.0, 2.5)
        } else {
            1.0
        };

        if sample_shift_x.abs() <= 1e-6
            && sample_shift_y.abs() <= 1e-6
            && sample_rot.abs() <= 1e-6
            && (zoom - 1.0).abs() <= 1e-6
        {
            return output.copy_from(src);
        }

        output.resize_clear(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 0.0);
        let inv_h = safe_div_f32(1.0, height as f32, 0.0);
        let inv_zoom = safe_div_f32(1.0, zoom, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let cos_r = sample_rot.cos();
        let sin_r = sample_rot.sin();

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let cy = (v - 0.5) * inv_zoom;

            for (x, dst) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let cx = (u - 0.5) * inv_zoom * aspect;

                let rx = (cx * cos_r - cy * sin_r) * inv_aspect;
                let ry = cx * sin_r + cy * cos_r;

                let su = 0.5 + rx + sample_shift_x;
                let sv = 0.5 + ry + sample_shift_y;

                let sampled = match border_mode {
                    // Auto-Zoom or Clamp Edges: clamp safely at frame boundary.
                    0 | 2 => src.sample_bilinear(su, sv, true).sanitized(),
                    // Mirror Edges: symmetric reflection outside [0, 1].
                    1 => src
                        .sample_bilinear(mirror_unit(su), mirror_unit(sv), true)
                        .sanitized(),
                    // Transparent outside [0, 1].
                    _ => {
                        if (0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv) {
                            src.sample_bilinear(su, sv, false).sanitized()
                        } else {
                            Rgba32F::TRANSPARENT
                        }
                    }
                };

                *dst = if sampled.a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    sampled
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
        TemporalFrame,
    };

    use super::*;

    fn mk_textured_frame(
        pool: &mut BufferPool,
        w: u32,
        h: u32,
        shift_x: f32,
        shift_y: f32,
    ) -> LinearFrame {
        let mut frame = pool.acquire(w, h).unwrap();
        for y in 0..h {
            let v = (y as f32 + 0.5) / h as f32 - shift_y;
            for x in 0..w {
                let u = (x as f32 + 0.5) / w as f32 - shift_x;
                // Smooth multi-frequency textured target with clear central landmark.
                let dx = u - 0.5;
                let dy = v - 0.5;
                let blob = (-(dx * dx + dy * dy) / 0.018).exp();
                let rings = 0.5 + 0.5 * (u * 22.0).sin() * (v * 18.0).cos();
                let luma = (0.15 + 0.65 * blob + 0.2 * rings).clamp(0.0, 1.0);
                frame.set_pixel(x, y, Rgba32F::new(luma, luma * 0.85, luma * 0.6, 1.0));
            }
        }
        frame
    }

    fn frame_sad(a: &LinearFrame, b: &LinearFrame) -> f32 {
        let (w, h) = (a.width(), a.height());
        let mut sum = 0.0_f32;
        for y in (h / 4)..(3 * h / 4) {
            for x in (w / 4)..(3 * w / 4) {
                let pa = a.get_pixel(x, y).unwrap().luma_rec709();
                let pb = b.get_pixel(x, y).unwrap().luma_rec709();
                sum += (pa - pb).abs();
            }
        }
        sum
    }

    #[test]
    fn surface_stabilize_cancels_single_frame_jitter_and_respects_identity() {
        let effect = SurfaceStabilizeEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 5.0), None);
        id_p.insert("smoothness", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 5.0), Some(IdentityClip::Source));
        assert!(effect.frames_needed(&id_p, 5.0).is_empty());

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("window_radius", ParamValue::Int(1));
        active.insert("smoothness", ParamValue::Double(1.0));
        active.insert("motion_mode", ParamValue::Choice(0));
        active.insert("border_mode", ParamValue::Choice(1)); // Mirror (no zoom scale change)
        assert_eq!(effect.frames_needed(&active, 10.0), vec![9.0, 11.0]);

        let (w, h) = (64u32, 64u32);
        let mut pool = BufferPool::new();
        let steady_prev = mk_textured_frame(&mut pool, w, h, 0.0, 0.0);
        let steady_next = mk_textured_frame(&mut pool, w, h, 0.0, 0.0);
        let jittered_cur = mk_textured_frame(&mut pool, w, h, 0.045, -0.03);

        let temporal = [
            TemporalFrame {
                time: 9.0,
                frame: &steady_prev,
            },
            TemporalFrame {
                time: 11.0,
                frame: &steady_next,
            },
        ];
        let inputs = RenderInputs {
            source: Some(&jittered_cur),
            temporal: &temporal,
            ..Default::default()
        };
        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut stabilized = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut stabilized, &active, &ctx, &mut pool)
            .unwrap();

        let err_before = frame_sad(&jittered_cur, &steady_prev);
        let err_after = frame_sad(&stabilized, &steady_prev);
        assert!(
            err_after < err_before * 0.35,
            "stabilization should substantially reduce jitter error: before={err_before} after={err_after}"
        );
    }
}
