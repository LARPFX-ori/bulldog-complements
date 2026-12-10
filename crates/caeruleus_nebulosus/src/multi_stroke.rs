//! **Bulldog Multi Stroke** — Multi-layer & animated gradient outline over alpha silhouettes or luma edges.
//!
//! Uses an exact `O(W * H)` Felzenszwalb-Huttenlocher 2D Euclidean distance transform to draw
//! 1 to 3 concentric anti-aliased stroke layers with customizable gaps, directional color
//! gradients, optional marching animated dashes, and Outside / Centered / Inside placement.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Caeruleus Nebulosus Multi Stroke effect.
pub const MULTI_STROKE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.multi_stroke";

const PLACEMENTS: [&str; 3] = ["Outside", "Centered", "Inside"];
const SOURCE_MODES: [&str; 2] = ["Alpha Silhouette", "Luma Threshold"];
const LAYER_OPTIONS: [&str; 3] = ["1 Layer", "2 Layers", "3 Layers"];
const EDT_INF: f32 = 1.0e12;
const MAX_STROKE_REACH_PX: f64 = 320.0;

/// Multi-layer animated gradient stroke plugin.
#[derive(Debug, Default)]
pub struct MultiStrokeEffect;

fn edt_1d(f: &[f32], out: &mut [f32]) {
    let n = f.len().min(out.len());
    if n == 0 {
        return;
    }
    let mut v = vec![0usize; n];
    let mut z = vec![0.0_f64; n + 1];
    let mut k = 0usize;
    let mut has_seed = false;

    for (q, &fq) in f.iter().take(n).enumerate() {
        if fq >= EDT_INF * 0.5 {
            continue;
        }
        if !has_seed {
            if let Some(slot) = v.get_mut(0) {
                *slot = q;
            }
            if let Some(z0) = z.get_mut(0) {
                *z0 = f64::NEG_INFINITY;
            }
            if let Some(z1) = z.get_mut(1) {
                *z1 = f64::INFINITY;
            }
            k = 0;
            has_seed = true;
            continue;
        }
        let qf = q as f64;
        loop {
            let vk = v.get(k).copied().unwrap_or(0);
            let fvk = f.get(vk).copied().unwrap_or(EDT_INF);
            let vkf = vk as f64;
            let denom = 2.0 * (qf - vkf);
            if denom <= 0.0 {
                break;
            }
            let s = ((f64::from(fq) + qf * qf) - (f64::from(fvk) + vkf * vkf)) / denom;
            let zk = z.get(k).copied().unwrap_or(f64::NEG_INFINITY);
            if s <= zk {
                if k == 0 {
                    if let Some(slot) = v.get_mut(0) {
                        *slot = q;
                    }
                    if let Some(z1) = z.get_mut(1) {
                        *z1 = f64::INFINITY;
                    }
                    break;
                }
                k -= 1;
            } else {
                k += 1;
                if let Some(slot) = v.get_mut(k) {
                    *slot = q;
                }
                if let Some(zk_slot) = z.get_mut(k) {
                    *zk_slot = s;
                }
                if let Some(zk1_slot) = z.get_mut(k + 1) {
                    *zk1_slot = f64::INFINITY;
                }
                break;
            }
        }
    }

    if !has_seed {
        for slot in out.iter_mut().take(n) {
            *slot = EDT_INF;
        }
        return;
    }

    let mut idx = 0usize;
    for (q, slot) in out.iter_mut().take(n).enumerate() {
        let qf = q as f64;
        while idx < k && z.get(idx + 1).copied().unwrap_or(f64::INFINITY) < qf {
            idx += 1;
        }
        let v_idx = v.get(idx).copied().unwrap_or(0);
        let fv = f.get(v_idx).copied().unwrap_or(EDT_INF);
        let d = qf - (v_idx as f64);
        *slot = (d * d + f64::from(fv)) as f32;
    }
}

fn edt_2d(mask: &[bool], w: usize, h: usize) -> Vec<f32> {
    let n = w.saturating_mul(h);
    let mut temp = vec![EDT_INF; n];
    let mut dist = vec![EDT_INF; n];
    let mut col_in = vec![EDT_INF; h];
    let mut col_out = vec![EDT_INF; h];

    // Vertical pass per column.
    for x in 0..w {
        for y in 0..h {
            let is_seed = mask.get(y * w + x).copied().unwrap_or(false);
            if let Some(c) = col_in.get_mut(y) {
                *c = if is_seed { 0.0 } else { EDT_INF };
            }
        }
        edt_1d(&col_in, &mut col_out);
        for y in 0..h {
            if let Some(t) = temp.get_mut(y * w + x) {
                *t = col_out.get(y).copied().unwrap_or(EDT_INF);
            }
        }
    }

    // Horizontal pass per row.
    let mut row_out = vec![EDT_INF; w];
    for y in 0..h {
        let start = y * w;
        if let Some(row_in) = temp.get(start..start + w) {
            edt_1d(row_in, &mut row_out);
            if let Some(dst_row) = dist.get_mut(start..start + w) {
                for (d, &sq) in dst_row.iter_mut().zip(row_out.iter()) {
                    *d = sq.max(0.0).sqrt();
                }
            }
        }
    }
    dist
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl MultiStrokeEffect {
    fn outer_padding(rect: RectD, params: &ParamSet) -> f64 {
        let placement = params.get_choice("placement", 0, PLACEMENTS.len());
        if placement == 2 {
            // Inside placement never expands bounds.
            return 0.0;
        }
        let width = params.get_double("width", 0.014, 0.0, 0.12);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let stroke_only = params.get_bool("stroke_only", false);
        if !stroke_only && (width <= 1e-6 || opacity <= 1e-6) {
            return 0.0;
        }
        let layers = (params.get_choice("layer_count", 1, LAYER_OPTIONS.len()) + 1) as f64;
        let gap = params.get_double("layer_gap", 0.006, 0.0, 0.06);
        let softness = params.get_double("softness", 0.002, 0.0, 0.03);
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        let reach = (layers * width + (layers - 1.0).max(0.0) * gap + softness * 2.0) * ref_dim;
        let mult = if placement == 1 { 0.55 } else { 1.05 };
        (reach * mult).min(MAX_STROKE_REACH_PX)
    }
}

impl EffectPlugin for MultiStrokeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MULTI_STROKE_ID.to_owned(),
            label: "Bulldog Multi Stroke".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Multi-layer Euclidean contour stroke supporting 1-3 concentric borders, directional color gradient, animated marching dashes, and alpha/luma silhouette extraction.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "source_mode",
                    "Contour Source",
                    "Extract silhouette from the alpha channel or from luminance threshold",
                    0,
                    &SOURCE_MODES,
                ),
                ParamDescriptor::choice(
                    "placement",
                    "Placement",
                    "Position of the stroke relative to the silhouette boundary",
                    0,
                    &PLACEMENTS,
                ),
                ParamDescriptor::choice(
                    "layer_count",
                    "Stroke Layers",
                    "Number of concentric outline bands rendered around the contour",
                    1,
                    &LAYER_OPTIONS,
                ),
                ParamDescriptor::double(
                    "width",
                    "Stroke Width",
                    "Primary outline width normalized to the shorter frame dimension",
                    0.014,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "layer_gap",
                    "Layer Gap",
                    "Spacing between concentric stroke layers",
                    0.006,
                    0.0,
                    0.06,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Edge Softness",
                    "Anti-aliased feather width along stroke edges",
                    0.002,
                    0.0,
                    0.03,
                ),
                ParamDescriptor::rgba(
                    "color_start",
                    "Primary Color A",
                    "Start color of the primary stroke gradient",
                    [1.0, 0.82, 0.18, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_end",
                    "Primary Color B",
                    "End color of the primary stroke gradient",
                    [1.0, 0.28, 0.55, 1.0],
                ),
                ParamDescriptor::rgba(
                    "secondary_color",
                    "Outer Layer Color",
                    "Color used for concentric outer stroke layers (layers 2 and 3)",
                    [0.15, 0.85, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "gradient_angle_deg",
                    "Gradient Angle",
                    "Angle of the directional color gradient in degrees",
                    35.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "dash_density",
                    "Dash Frequency",
                    "0 = solid continuous stroke; >0 renders repeating dashes along the contour",
                    0.0,
                    0.0,
                    40.0,
                ),
                ParamDescriptor::double(
                    "dash_duty",
                    "Dash Fill Ratio",
                    "Proportion of each dash cycle that is visible",
                    0.55,
                    0.1,
                    0.9,
                ),
                ParamDescriptor::double(
                    "dash_speed",
                    "Dash Speed",
                    "Animated marching speed of dashes in cycles per second",
                    1.0,
                    -5.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of all generated stroke layers",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "stroke_only",
                    "Stroke Only",
                    "Render only the multi-layer stroke without the original interior",
                    false,
                ),
            ],
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::outer_padding(src_rod, params);
        if pad > 0.0 {
            src_rod.expand(pad, pad)
        } else {
            src_rod
        }
    }

    fn regions_of_interest(
        &self,
        requested_roi: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::outer_padding(requested_roi, params);
        if pad > 0.0 {
            requested_roi.expand(pad, pad)
        } else {
            requested_roi
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let width = params.get_double("width", 0.014, 0.0, 0.12);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let stroke_only = params.get_bool("stroke_only", false);
        if !stroke_only && (width <= 1e-6 || opacity <= 1e-6) {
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
        let src = inputs.source.ok_or(CoreError::MissingInputClip("Source"))?;
        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidDimensions { width, height });
        }

        let source_mode = params.get_choice("source_mode", 0, SOURCE_MODES.len());
        let placement = params.get_choice("placement", 0, PLACEMENTS.len());
        let layer_count = params.get_choice("layer_count", 1, LAYER_OPTIONS.len()) + 1;
        let width_norm = params.get_double("width", 0.014, 0.0, 0.12);
        let gap_norm = params.get_double("layer_gap", 0.006, 0.0, 0.06);
        let soft_norm = params.get_double("softness", 0.002, 0.0, 0.03);
        let c_start = params.get_rgba("color_start", [1.0, 0.82, 0.18, 1.0]);
        let c_end = params.get_rgba("color_end", [1.0, 0.28, 0.55, 1.0]);
        let c_sec = params.get_rgba("secondary_color", [0.15, 0.85, 1.0, 1.0]);
        let grad_angle =
            (params.get_double("gradient_angle_deg", 35.0, -180.0, 180.0) as f32).to_radians();
        let dash_density = params.get_double("dash_density", 0.0, 0.0, 40.0) as f32;
        let dash_duty = params.get_double("dash_duty", 0.55, 0.1, 0.9) as f32;
        let dash_speed = params.get_double("dash_speed", 1.0, -5.0, 5.0) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let stroke_only = params.get_bool("stroke_only", false);

        if !stroke_only && (width_norm <= 1e-6 || opacity <= 1e-6) {
            return output.copy_from(src);
        }

        let w = width as usize;
        let h = height as usize;
        let mut inside_mask = vec![false; w.saturating_mul(h)];
        let mut outside_mask = vec![false; w.saturating_mul(h)];
        let mut sum_x = 0.0_f64;
        let mut sum_y = 0.0_f64;
        let mut inside_cnt = 0u64;

        for y in 0..height {
            if (y & 31) == 0 && ctx.abort.is_aborted() {
                return Err(CoreError::Aborted);
            }
            let Some(row) = src.row(y) else {
                continue;
            };
            let row_off = (y as usize) * w;
            for (x_idx, px) in row.iter().enumerate() {
                let is_inside = if source_mode == 0 {
                    px.a >= 0.5
                } else {
                    px.luma_rec709() >= 0.35
                };
                if let Some(m) = inside_mask.get_mut(row_off + x_idx) {
                    *m = is_inside;
                }
                if let Some(m) = outside_mask.get_mut(row_off + x_idx) {
                    *m = !is_inside;
                }
                if is_inside {
                    sum_x += x_idx as f64;
                    sum_y += f64::from(y);
                    inside_cnt += 1;
                }
            }
        }

        let dist_outside = edt_2d(&inside_mask, w, h);
        if ctx.abort.is_aborted() {
            return Err(CoreError::Aborted);
        }
        let dist_inside = edt_2d(&outside_mask, w, h);

        let stroke_px =
            (normalized_radius_to_pixels(width_norm, width, height, MAX_STROKE_REACH_PX as u32)
                as f32)
                .max(0.5);
        let gap_px =
            normalized_radius_to_pixels(gap_norm, width, height, MAX_STROKE_REACH_PX as u32) as f32;
        let soft_px =
            (normalized_radius_to_pixels(soft_norm, width, height, MAX_STROKE_REACH_PX as u32)
                as f32)
                .max(0.75);

        let cx = if inside_cnt > 0 {
            (sum_x / (inside_cnt as f64)) as f32
        } else {
            (width as f32) * 0.5
        };
        let cy = if inside_cnt > 0 {
            (sum_y / (inside_cnt as f64)) as f32
        } else {
            (height as f32) * 0.5
        };

        let (gs, gc) = grad_angle.sin_cos();
        let t_sec = sanitize_f64(ctx.frame_time, 0.0) as f32 / 30.0;
        let dash_phase = t_sec * dash_speed;

        let col_a = Rgba32F::new(c_start[0], c_start[1], c_start[2], c_start[3]);
        let col_b = Rgba32F::new(c_end[0], c_end[1], c_end[2], c_end[3]);
        let col_sec = Rgba32F::new(c_sec[0], c_sec[1], c_sec[2], c_sec[3]);

        output.resize_clear(width, height)?;
        let wf = width as f32;
        let hf = height as f32;

        render_rows_parallel(output, ctx.abort, |y, dst_row| {
            let Some(src_row) = src.row(y) else {
                return;
            };
            let row_off = (y as usize) * w;
            let v = safe_div_f32(y as f32 + 0.5, hf, 0.5);

            for (x_idx, dst_px) in dst_row.iter_mut().enumerate() {
                let s = src_row.get(x_idx).copied().unwrap_or(Rgba32F::TRANSPARENT);
                let d_out = dist_outside
                    .get(row_off + x_idx)
                    .copied()
                    .unwrap_or(EDT_INF);
                let d_in = dist_inside.get(row_off + x_idx).copied().unwrap_or(EDT_INF);

                // Signed distance: positive outside silhouette, negative inside silhouette.
                let signed_d = if d_out > 0.0 { d_out } else { -d_in };

                // Directional gradient across the frame.
                let u = safe_div_f32(x_idx as f32 + 0.5, wf, 0.5);
                let grad_t = safe_clamp_f32((u - 0.5) * gc + (v - 0.5) * gs + 0.5, 0.0, 1.0);
                let primary_col = col_a.lerp(col_b, grad_t);

                // Optional animated marching dash mask based on angle around silhouette centroid.
                let dash_mask = if dash_density > 0.05 {
                    let ang = (y as f32 - cy).atan2(x_idx as f32 - cx);
                    let norm_ang =
                        (ang / TAU + 0.5 + dash_phase / dash_density.max(1.0)).rem_euclid(1.0);
                    let cyc = (norm_ang * dash_density).fract();
                    let feather = 0.06_f32;
                    let enter = smoothstep(0.0, feather, cyc);
                    let exit = 1.0 - smoothstep((dash_duty - feather).max(0.0), dash_duty, cyc);
                    enter * exit
                } else {
                    1.0
                };

                let mut best_cov = 0.0_f32;
                let mut best_col = primary_col;

                for layer in 0..layer_count {
                    let lf = layer as f32;
                    let band_w = if layer == 0 {
                        stroke_px
                    } else {
                        (stroke_px * (0.72_f32).powi(layer as i32)).max(1.0)
                    };
                    let offset = lf * (stroke_px + gap_px);
                    let (lo, hi) = match placement {
                        // Outside
                        0 => (offset, offset + band_w),
                        // Centered
                        1 => {
                            if layer == 0 {
                                (-band_w * 0.5, band_w * 0.5)
                            } else {
                                (
                                    band_w * 0.5 + offset - stroke_px * 0.5,
                                    band_w * 0.5 + offset - stroke_px * 0.5 + band_w,
                                )
                            }
                        }
                        // Inside
                        _ => (-(offset + band_w), -offset),
                    };

                    let in_lo = smoothstep(lo - soft_px, lo + soft_px * 0.35, signed_d);
                    let in_hi = 1.0 - smoothstep(hi - soft_px * 0.35, hi + soft_px, signed_d);
                    let layer_cov = safe_clamp_f32(in_lo * in_hi * dash_mask, 0.0, 1.0);
                    if layer_cov > best_cov {
                        best_cov = layer_cov;
                        best_col = if layer == 0 {
                            primary_col
                        } else if layer == 1 {
                            col_sec
                        } else {
                            col_sec.lerp(primary_col, 0.5)
                        };
                    }
                }

                let stroke_a = safe_clamp_f32(best_cov * opacity * best_col.a, 0.0, 1.0);
                if stroke_only {
                    *dst_px = Rgba32F::new(best_col.r, best_col.g, best_col.b, stroke_a);
                } else if placement == 0 {
                    // Outside: source over stroke so interior edges remain crisp.
                    let sa = safe_clamp_f32(s.a, 0.0, 1.0);
                    let out_a = sa + stroke_a * (1.0 - sa);
                    if out_a > 1e-6 {
                        let inv_a = 1.0 / out_a;
                        *dst_px = Rgba32F::new(
                            (s.r * sa + best_col.r * stroke_a * (1.0 - sa)) * inv_a,
                            (s.g * sa + best_col.g * stroke_a * (1.0 - sa)) * inv_a,
                            (s.b * sa + best_col.b * stroke_a * (1.0 - sa)) * inv_a,
                            out_a,
                        );
                    } else {
                        *dst_px = Rgba32F::TRANSPARENT;
                    }
                } else {
                    // Centered / Inside: stroke over source.
                    let sa = safe_clamp_f32(s.a, 0.0, 1.0);
                    let out_a = stroke_a + sa * (1.0 - stroke_a);
                    if out_a > 1e-6 {
                        let inv_a = 1.0 / out_a;
                        *dst_px = Rgba32F::new(
                            (best_col.r * stroke_a + s.r * sa * (1.0 - stroke_a)) * inv_a,
                            (best_col.g * stroke_a + s.g * sa * (1.0 - stroke_a)) * inv_a,
                            (best_col.b * stroke_a + s.b * sa * (1.0 - stroke_a)) * inv_a,
                            out_a,
                        );
                    } else {
                        *dst_px = Rgba32F::TRANSPARENT;
                    }
                }
            }
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, RectI};

    use super::*;

    fn mk_ctx(t: f64, w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn multi_stroke_renders_concentric_layers_and_expands_rod() {
        let effect = MultiStrokeEffect;
        let desc = effect.descriptor();
        let mut params = ParamSet::defaults_from(&desc.params);

        let rod = RectD::new(0.0, 0.0, 100.0, 100.0);
        assert!(effect.region_of_definition(rod, &params, 0.0).width() > 100.0);

        let mut id_p = params.clone();
        id_p.insert("width", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 64).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 22..42u32 {
            for x in 22..42u32 {
                src.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        params.insert("layer_count", ParamValue::Choice(1)); // 2 layers
        params.insert("width", ParamValue::Double(0.05));
        params.insert("layer_gap", ParamValue::Double(0.03));

        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &mk_ctx(0.0, 64, 64), &mut pool)
            .unwrap();

        // Interior stays white, primary ring outside at x=20 has opaque stroke, far corner stays transparent.
        assert!(out.get_pixel(32, 32).unwrap().r > 0.95);
        assert!(out.get_pixel(20, 32).unwrap().a > 0.5);
        assert!(out.get_pixel(1, 1).unwrap().a < 0.05);
    }
}
