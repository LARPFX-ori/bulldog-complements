//! Temporal inverse-compositional Lucas-Kanade planar tracker, stabilizer, and surface insert.

use std::sync::atomic::{AtomicU64, Ordering};

use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, HandleShape, IdentityClip, LinearFrame, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

use crate::Homography;

/// OpenFX identifier for the TrackerMan Planar Tracker temporal plugin.
pub const PLANAR_TRACKER_ID: &str = "br.com.bulldog.complements.tracker_man.planar_tracker";

const MOTION_MODELS: [&str; 3] = ["Translation", "Affine (6-DOF)", "Projective (8-DOF)"];
const OUTPUT_MODES: [&str; 3] = ["Stabilize", "Insert Overlay", "Tracking Grid"];

/// Hard upper bound on IC-LK Gauss-Newton iterations per render (§0.5).
pub const MAX_LK_ITERATIONS: usize = 16;
/// Fixed template lattice resolution along each axis (20x20 = 400 samples).
const TEMPLATE_GRID: usize = 20;

/// Solves a symmetric/general `N x N` linear system `A x = b` (`N <= 8`) using
/// Gaussian elimination with partial pivoting, returning `None` if singular.
fn solve_linear_system<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for col in 0..N {
        let mut pivot_row = col;
        let mut pivot_abs = a.get(col).and_then(|r| r.get(col)).copied()?.abs();
        for row in (col + 1)..N {
            let val = a.get(row).and_then(|r| r.get(col)).copied()?.abs();
            if val > pivot_abs {
                pivot_abs = val;
                pivot_row = row;
            }
        }
        if !pivot_abs.is_finite() || pivot_abs <= 1e-12 {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
        }
        let diag = a.get(col).and_then(|r| r.get(col)).copied()?;
        let pivot_b = b.get(col).copied()?;
        for row in (col + 1)..N {
            let factor = a.get(row).and_then(|r| r.get(col)).copied()? / diag;
            if let (Some(dst_b), Some(row_vals)) = (b.get_mut(row), a.get(col).copied()) {
                *dst_b -= factor * pivot_b;
                if let Some(target_row) = a.get_mut(row) {
                    for (t, &p) in target_row.iter_mut().zip(row_vals.iter()).skip(col) {
                        *t -= factor * p;
                    }
                }
            }
        }
    }

    let mut x = [0.0_f64; N];
    for row in (0..N).rev() {
        let mut sum = b.get(row).copied()?;
        if let Some(a_row) = a.get(row) {
            for (c, &coeff) in a_row.iter().enumerate().skip(row + 1) {
                sum -= coeff * x.get(c).copied()?;
            }
            let diag = a_row.get(row).copied()?;
            if !diag.is_finite() || diag.abs() <= 1e-12 {
                return None;
            }
            let val = sum / diag;
            if !val.is_finite() {
                return None;
            }
            if let Some(slot) = x.get_mut(row) {
                *slot = val;
            }
        }
    }
    Some(x)
}

/// Estimates the planar homography mapping points on `template` (inside `ref_quad`) to
/// corresponding points on `target`, via coarse translation search + Inverse-Compositional LK.
#[must_use]
pub fn estimate_planar_homography(
    template: &LinearFrame,
    target: &LinearFrame,
    ref_quad: [[f32; 2]; 4],
    motion_model: usize,
    search_radius: f32,
    max_iters: usize,
) -> Option<Homography> {
    let ref_h =
        Homography::unit_square_to_quad(ref_quad[0], ref_quad[1], ref_quad[2], ref_quad[3])?;
    let step = 1.0_f32 / (TEMPLATE_GRID as f32 + 1.0);
    let eps = step * 0.5;

    // Sample template luminance and unit-square spatial gradients once.
    let mut tpl_samples =
        [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); TEMPLATE_GRID * TEMPLATE_GRID];
    let mut idx = 0usize;
    for gy in 0..TEMPLATE_GRID {
        let t = (gy as f32 + 1.0) * step;
        for gx in 0..TEMPLATE_GRID {
            let s = (gx as f32 + 1.0) * step;
            let (u, v) = ref_h.map_point(s, t)?;
            let l_c = template.sample_bilinear(u, v, true).luma_rec709();
            let (u_xp, v_xp) = ref_h.map_point(s + eps, t).unwrap_or((u, v));
            let (u_xm, v_xm) = ref_h.map_point(s - eps, t).unwrap_or((u, v));
            let (u_yp, v_yp) = ref_h.map_point(s, t + eps).unwrap_or((u, v));
            let (u_ym, v_ym) = ref_h.map_point(s, t - eps).unwrap_or((u, v));
            let dl_ds = (template.sample_bilinear(u_xp, v_xp, true).luma_rec709()
                - template.sample_bilinear(u_xm, v_xm, true).luma_rec709())
                / (2.0 * eps);
            let dl_dt = (template.sample_bilinear(u_yp, v_yp, true).luma_rec709()
                - template.sample_bilinear(u_ym, v_ym, true).luma_rec709())
                / (2.0 * eps);
            if let Some(slot) = tpl_samples.get_mut(idx) {
                *slot = (s - 0.5, t - 0.5, l_c, dl_ds, dl_dt);
            }
            idx += 1;
        }
    }

    // Coarse 5x5 translation seed search over `[-search_radius, +search_radius]` in frame UV.
    let mut best_du = 0.0_f32;
    let mut best_dv = 0.0_f32;
    let mut best_err = f64::INFINITY;
    let coarse_r = safe_clamp_f32(search_radius, 0.0, 0.25);
    if coarse_r > 1e-4 {
        for iy in -2..=2_i32 {
            let dv = (iy as f32 * 0.5) * coarse_r;
            for ix in -2..=2_i32 {
                let du = (ix as f32 * 0.5) * coarse_r;
                let mut err = 0.0_f64;
                for &(x, y, l_t, _, _) in tpl_samples.iter().step_by(2) {
                    if let Some((u, v)) = ref_h.map_point(x + 0.5, y + 0.5) {
                        let l_i = target.sample_bilinear(u + du, v + dv, true).luma_rec709();
                        let d = f64::from(l_i - l_t);
                        err += d * d;
                    }
                }
                if err < best_err {
                    best_err = err;
                    best_du = du;
                    best_dv = dv;
                }
            }
        }
    }

    // Initialize warp `W: unit_square -> target_frame` from `ref_quad + coarse_shift`.
    let mut warp = Homography::unit_square_to_quad(
        [ref_quad[0][0] + best_du, ref_quad[0][1] + best_dv],
        [ref_quad[1][0] + best_du, ref_quad[1][1] + best_dv],
        [ref_quad[2][0] + best_du, ref_quad[2][1] + best_dv],
        [ref_quad[3][0] + best_du, ref_quad[3][1] + best_dv],
    )?;

    // Centering transforms between unit square `[0, 1]^2` and centered `[-0.5, 0.5]^2`.
    let shift_to_unit =
        Homography::from_matrix([[1.0, 0.0, 0.5], [0.0, 1.0, 0.5], [0.0, 0.0, 1.0]]);
    let shift_from_unit =
        Homography::from_matrix([[1.0, 0.0, -0.5], [0.0, 1.0, -0.5], [0.0, 0.0, 1.0]]);

    let dof = match motion_model {
        0 => 2usize, // Translation only
        1 => 6usize, // Affine
        _ => 8usize, // Full projective homography
    };

    // Precompute Gauss-Newton Hessian `H = J^T J + lambda * I` once (inverse-compositional).
    let mut hessian = [[0.0_f64; 8]; 8];
    for &(x, y, _, gx, gy) in &tpl_samples {
        let j = jacobian_row(
            f64::from(x),
            f64::from(y),
            f64::from(gx),
            f64::from(gy),
            dof,
        );
        for (r, h_row) in hessian.iter_mut().enumerate() {
            let jr = j.get(r).copied().unwrap_or(0.0);
            for (c, cell) in h_row.iter_mut().enumerate() {
                *cell += jr * j.get(c).copied().unwrap_or(0.0);
            }
        }
    }
    // Levenberg-Marquardt ridge damping ensures invertibility even on flat/untextured plates.
    let damping = 1e-3_f64;
    for (i, row) in hessian.iter_mut().enumerate() {
        if let Some(diag) = row.get_mut(i) {
            *diag += if i < dof { damping } else { 1.0 };
        }
    }

    let iters = max_iters.clamp(1, MAX_LK_ITERATIONS);
    for _ in 0..iters {
        let mut rhs = [0.0_f64; 8];
        for &(x, y, l_t, gx, gy) in &tpl_samples {
            let Some((u, v)) = warp.map_point(x + 0.5, y + 0.5) else {
                continue;
            };
            let l_i = target.sample_bilinear(u, v, true).luma_rec709();
            let diff = f64::from(l_i - l_t);
            let j = jacobian_row(
                f64::from(x),
                f64::from(y),
                f64::from(gx),
                f64::from(gy),
                dof,
            );
            for (r, slot) in rhs.iter_mut().enumerate() {
                *slot += j.get(r).copied().unwrap_or(0.0) * diff;
            }
        }

        let Some(dp) = solve_linear_system(hessian, rhs) else {
            break;
        };

        // Clamp step magnitude to prevent divergence on extreme illumination changes.
        let mut step_norm2 = 0.0_f64;
        let mut clamped = [0.0_f64; 8];
        for (slot, &v) in clamped.iter_mut().zip(dp.iter()).take(dof) {
            let c = v.clamp(-0.2, 0.2);
            step_norm2 += c * c;
            *slot = c;
        }

        // Incremental warp in centered coordinates: `ΔW(dp)`.
        let delta_centered = if dof == 2 {
            Homography::from_matrix([
                [1.0, 0.0, clamped[0]],
                [0.0, 1.0, clamped[1]],
                [0.0, 0.0, 1.0],
            ])
        } else {
            Homography::from_matrix([
                [1.0 + clamped[2], clamped[3], clamped[0]],
                [clamped[4], 1.0 + clamped[5], clamped[1]],
                [clamped[6], clamped[7], 1.0],
            ])
        };
        let Some(delta_inv) = delta_centered.inverse() else {
            break;
        };
        // Inverse-compositional update: `W <- W * T_unit * ΔW^{-1} * T_centered`.
        let unit_delta_inv = shift_to_unit.compose(&delta_inv).compose(&shift_from_unit);
        warp = warp.compose(&unit_delta_inv);

        if step_norm2 <= 1e-9 {
            break;
        }
    }

    // Frame-to-frame homography `H_frame = W * ref_h^{-1}` mapping template frame -> target frame.
    let ref_inv = ref_h.inverse()?;
    Some(warp.compose(&ref_inv))
}

#[inline]
fn jacobian_row(x: f64, y: f64, gx: f64, gy: f64, dof: usize) -> [f64; 8] {
    let mut j = [0.0_f64; 8];
    // Parameters ordered: [tx, ty, h00, h01, h10, h11, h20, h21]
    j[0] = gx;
    j[1] = gy;
    if dof >= 6 {
        j[2] = gx * x;
        j[3] = gx * y;
        j[4] = gy * x;
        j[5] = gy * y;
    }
    if dof >= 8 {
        let dot = gx * x + gy * y;
        j[6] = -dot * x;
        j[7] = -dot * y;
    }
    j
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, a: [f32; 2], b: [f32; 2]) -> f32 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-8 {
        safe_clamp_f32(((px - a[0]) * abx + (py - a[1]) * aby) / len2, 0.0, 1.0)
    } else {
        0.0
    };
    let cx = a[0] + t * abx;
    let cy = a[1] + t * aby;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// Temporal inverse-compositional Lucas-Kanade planar tracker, stabilizer, and surface inserter.
#[derive(Debug, Default)]
pub struct PlanarTrackerEffect {
    analysis_triggers: AtomicU64,
}

impl PlanarTrackerEffect {
    /// Returns the number of times the user triggered `analyze_motion`.
    #[must_use]
    pub fn analysis_trigger_count(&self) -> u64 {
        self.analysis_triggers.load(Ordering::Relaxed)
    }
}

impl EffectPlugin for PlanarTrackerEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PLANAR_TRACKER_ID.to_owned(),
            label: "Bulldog Planar Tracker".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Temporal inverse-compositional Lucas-Kanade planar homography tracker for surface stabilization, corner-pin insert, and tracking verification.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::int(
                    "reference_frame",
                    "Reference Frame",
                    "Timeline frame index used as the planar tracking template",
                    0,
                    0,
                    1_000_000,
                ),
                ParamDescriptor::push_button(
                    "analyze_motion",
                    "Re-Analyze Planar Track",
                    "Trigger re-evaluation of the planar homography against the reference frame",
                ),
                ParamDescriptor::choice(
                    "motion_model",
                    "Motion Model",
                    "Planar motion degrees of freedom solved by inverse-compositional Lucas-Kanade",
                    2,
                    &MOTION_MODELS,
                ),
                ParamDescriptor::choice(
                    "output_mode",
                    "Output Mode",
                    "Stabilize Source, warp optional Insert clip onto tracked quad, or draw Tracking Grid",
                    0,
                    &OUTPUT_MODES,
                ),
                ParamDescriptor::point2d(
                    "ref_bl",
                    "Region Bottom Left",
                    "Normalized bottom-left corner of the tracked planar region on Reference Frame",
                    [0.25, 0.25],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::point2d(
                    "ref_br",
                    "Region Bottom Right",
                    "Normalized bottom-right corner of the tracked planar region on Reference Frame",
                    [0.75, 0.25],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::point2d(
                    "ref_tl",
                    "Region Top Left",
                    "Normalized top-left corner of the tracked planar region on Reference Frame",
                    [0.25, 0.75],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::point2d(
                    "ref_tr",
                    "Region Top Right",
                    "Normalized top-right corner of the tracked planar region on Reference Frame",
                    [0.75, 0.75],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "search_radius",
                    "Search Radius",
                    "Coarse translation search radius as a fraction of frame size",
                    0.08,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::int(
                    "iterations",
                    "Solver Iterations",
                    "Maximum Gauss-Newton inverse-compositional refinement steps",
                    12,
                    1,
                    MAX_LK_ITERATIONS as i32,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original Source (0.0) and tracked result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        let col = [0.20, 0.95, 0.55, 1.0];
        Some(
            OverlaySpec::polygon(
                vec![
                    OverlayHandle::new("ref_bl", "Bottom Left")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("ref_br", "Bottom Right")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("ref_tr", "Top Right")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("ref_tl", "Top Left")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                ],
                col,
            )
            .with_group_move("Move Track Quad"),
        )
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![AuxClipDescriptor::optional("Insert")]
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, _frame_time: f64) -> Vec<f64> {
        let ref_frame = params.get_int("reference_frame", 0, 0, 1_000_000);
        vec![f64::from(ref_frame)]
    }

    fn on_param_changed(&self, param_name: &str, _params: &ParamSet, _frame_time: f64) {
        if param_name == "analyze_motion" {
            self.analysis_triggers.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn is_identity(&self, params: &ParamSet, frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let mode = params.get_choice("output_mode", 0, OUTPUT_MODES.len());
        let ref_frame = f64::from(params.get_int("reference_frame", 0, 0, 1_000_000));
        if mode == 0 && (frame_time - ref_frame).abs() <= 1e-6 {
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
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let ref_frame_idx = params.get_int("reference_frame", 0, 0, 1_000_000);
        let motion_model = params.get_choice("motion_model", 2, MOTION_MODELS.len());
        let output_mode = params.get_choice("output_mode", 0, OUTPUT_MODES.len());
        let ref_bl = params.get_point2d("ref_bl", [0.25, 0.25], [0.0, 0.0], [1.0, 1.0]);
        let ref_br = params.get_point2d("ref_br", [0.75, 0.25], [0.0, 0.0], [1.0, 1.0]);
        let ref_tl = params.get_point2d("ref_tl", [0.25, 0.75], [0.0, 0.0], [1.0, 1.0]);
        let ref_tr = params.get_point2d("ref_tr", [0.75, 0.75], [0.0, 0.0], [1.0, 1.0]);
        let search_radius = params.get_double("search_radius", 0.08, 0.0, 0.25) as f32;
        let iterations = params.get_int("iterations", 12, 1, MAX_LK_ITERATIONS as i32) as usize;

        let ref_quad = [ref_bl, ref_br, ref_tr, ref_tl];
        let tpl = inputs
            .temporal_frame(f64::from(ref_frame_idx), 0.5)
            .unwrap_or(src);

        // Estimate planar homography `H_ref_to_cur` from reference frame to current frame.
        let h_ref_to_cur = if (ctx.frame_time - f64::from(ref_frame_idx)).abs() <= 1e-6 {
            Homography::identity()
        } else {
            estimate_planar_homography(tpl, src, ref_quad, motion_model, search_radius, iterations)
                .unwrap_or_else(Homography::identity)
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        match output_mode {
            1 => {
                // Insert Overlay: warp optional `Insert` clip onto tracked quadrilateral.
                let Some(insert_clip) = inputs.aux_clip("Insert") else {
                    return output.copy_from(src);
                };
                let Some(ref_h) = Homography::unit_square_to_quad(ref_bl, ref_br, ref_tr, ref_tl)
                else {
                    return output.copy_from(src);
                };
                let Some(cur_to_unit) = h_ref_to_cur.compose(&ref_h).inverse() else {
                    return output.copy_from(src);
                };
                render_rows_parallel(output, ctx.abort, |y, out_row| {
                    let v = (y as f32 + 0.5) * inv_h;
                    let start = (y as usize).saturating_mul(w_usize);
                    let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                        return;
                    };
                    for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                        let u = (x as f32 + 0.5) * inv_w;
                        let base = s.sanitized();
                        if let Some((iu, iv)) = cur_to_unit.map_point(u, v)
                            && (0.0..=1.0).contains(&iu)
                            && (0.0..=1.0).contains(&iv)
                        {
                            let mut ins = insert_clip.sample_bilinear(iu, iv, true).sanitized();
                            ins.a = safe_clamp_f32(ins.a * mix, 0.0, 1.0);
                            *o = ins.over(base);
                        } else {
                            *o = base;
                        }
                    }
                })
            }
            2 => {
                // Tracking Grid: draw tracked quadrilateral edges over Source.
                let tracked_corners = [
                    h_ref_to_cur
                        .map_point(ref_bl[0], ref_bl[1])
                        .unwrap_or((ref_bl[0], ref_bl[1])),
                    h_ref_to_cur
                        .map_point(ref_br[0], ref_br[1])
                        .unwrap_or((ref_br[0], ref_br[1])),
                    h_ref_to_cur
                        .map_point(ref_tr[0], ref_tr[1])
                        .unwrap_or((ref_tr[0], ref_tr[1])),
                    h_ref_to_cur
                        .map_point(ref_tl[0], ref_tl[1])
                        .unwrap_or((ref_tl[0], ref_tl[1])),
                ];
                let pts = [
                    [tracked_corners[0].0, tracked_corners[0].1],
                    [tracked_corners[1].0, tracked_corners[1].1],
                    [tracked_corners[2].0, tracked_corners[2].1],
                    [tracked_corners[3].0, tracked_corners[3].1],
                ];
                let thickness = (inv_h * 1.8).max(0.004);
                let overlay_color = Rgba32F::new(0.1, 0.95, 0.35, safe_clamp_f32(mix, 0.0, 1.0));
                render_rows_parallel(output, ctx.abort, |y, out_row| {
                    let v = (y as f32 + 0.5) * inv_h;
                    let start = (y as usize).saturating_mul(w_usize);
                    let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                        return;
                    };
                    for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                        let u = (x as f32 + 0.5) * inv_w;
                        let d0 = dist_point_to_segment(u, v, pts[0], pts[1]);
                        let d1 = dist_point_to_segment(u, v, pts[1], pts[2]);
                        let d2 = dist_point_to_segment(u, v, pts[2], pts[3]);
                        let d3 = dist_point_to_segment(u, v, pts[3], pts[0]);
                        let d = d0.min(d1).min(d2).min(d3);
                        let base = s.sanitized();
                        if d <= thickness {
                            *o = overlay_color.over(base);
                        } else {
                            *o = base;
                        }
                    }
                })
            }
            _ => {
                // Stabilize: sample current frame at `H_ref_to_cur(u, v)` to cancel planar motion.
                render_rows_parallel(output, ctx.abort, |y, out_row| {
                    let v = (y as f32 + 0.5) * inv_h;
                    let start = (y as usize).saturating_mul(w_usize);
                    let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                        return;
                    };
                    for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                        let u = (x as f32 + 0.5) * inv_w;
                        let stab = h_ref_to_cur
                            .map_point(u, v)
                            .map_or(Rgba32F::TRANSPARENT, |(su, sv)| {
                                src.sample_bilinear(su, sv, false)
                            });
                        if mix < 1.0 - 1e-6 {
                            *o = s
                                .sanitized()
                                .premultiply()
                                .lerp(stab.premultiply(), mix)
                                .unpremultiply();
                        } else {
                            *o = stab;
                        }
                    }
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
        TemporalFrame,
    };

    use super::*;

    fn textured_frame(
        pool: &mut BufferPool,
        w: u32,
        h: u32,
        shift_u: f32,
        shift_v: f32,
    ) -> LinearFrame {
        let mut frame = pool.acquire(w, h).unwrap();
        for y in 0..h {
            let v = (y as f32 + 0.5) / h as f32 - shift_v;
            for x in 0..w {
                let u = (x as f32 + 0.5) / w as f32 - shift_u;
                // Smooth rich 2D texture with clear gradients in both X and Y.
                let val = 0.5
                    + 0.25 * (u * 14.0).sin() * (v * 10.0).cos()
                    + 0.20 * ((u * 22.0 + v * 17.0).cos());
                let c = safe_clamp_f32(val, 0.05, 0.95);
                frame.set_pixel(x, y, Rgba32F::new(c, c * 0.9, c * 0.8, 1.0));
            }
        }
        frame
    }

    #[test]
    fn planar_tracker_recovers_translation_and_stabilizes_shifted_frame() {
        let effect = PlanarTrackerEffect::default();
        assert!(effect.uses_temporal_access());
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.frames_needed(&params, 5.0), vec![0.0]);
        effect.on_param_changed("analyze_motion", &params, 5.0);
        assert_eq!(effect.analysis_trigger_count(), 1);

        let mut pool = BufferPool::new();
        let ref_frame = textured_frame(&mut pool, 64, 64, 0.0, 0.0);
        let shifted_frame = textured_frame(&mut pool, 64, 64, 0.06, -0.04);

        let quad = [[0.2, 0.2], [0.8, 0.2], [0.8, 0.8], [0.2, 0.8]];
        let est = estimate_planar_homography(&ref_frame, &shifted_frame, quad, 2, 0.1, 14).unwrap();
        let (tu, tv) = est.map_point(0.5, 0.5).unwrap();
        assert!(
            (tu - 0.56).abs() < 0.015 && (tv - 0.46).abs() < 0.015,
            "estimated center ({tu}, {tv}) expected ~(0.56, 0.46)"
        );

        // Full Stabilize render aligns shifted_frame back to ref_frame in the center.
        params.insert("output_mode", ParamValue::Choice(0));
        let temporal = [TemporalFrame {
            time: 0.0,
            frame: &ref_frame,
        }];
        let inputs = RenderInputs {
            source: Some(&shifted_frame),
            temporal: &temporal,
            ..Default::default()
        };
        let ctx = RenderContext {
            frame_time: 5.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 64),
            rod: RectD::new(0.0, 0.0, 64.0, 64.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let mut err_before = 0.0_f32;
        let mut err_after = 0.0_f32;
        for y in 20..44u32 {
            for x in 20..44u32 {
                let r = ref_frame.get_pixel(x, y).unwrap().r;
                let s = shifted_frame.get_pixel(x, y).unwrap().r;
                let o = out.get_pixel(x, y).unwrap().r;
                err_before += (s - r).abs();
                err_after += (o - r).abs();
            }
        }
        assert!(
            err_after < err_before * 0.25,
            "stabilization must dramatically reduce alignment error: before={err_before} after={err_after}"
        );
    }
}
