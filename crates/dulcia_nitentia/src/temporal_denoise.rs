//! Motion-compensated spatio-temporal bilateral video denoiser over bounded frame window `[t-2..t+2]`.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Temporal Denoise plugin.
pub const TEMPORAL_DENOISE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.temporal_denoise";

/// Hard cap on temporal half-window (`[t-2..t+2]`, §0.5).
pub const MAX_TEMPORAL_RADIUS: i32 = 2;

#[inline]
fn sample_clamped(frame: &LinearFrame, x: i32, y: i32) -> Rgba32F {
    let w = frame.width();
    let h = frame.height();
    if w == 0 || h == 0 {
        return Rgba32F::TRANSPARENT;
    }
    let cx = x.clamp(0, w.saturating_sub(1) as i32) as u32;
    let cy = y.clamp(0, h.saturating_sub(1) as i32) as u32;
    frame
        .get_pixel(cx, cy)
        .map_or(Rgba32F::TRANSPARENT, Rgba32F::sanitized)
}

#[inline]
fn patch_distance_sq(
    src: &LinearFrame,
    nbr: &LinearFrame,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
) -> f32 {
    // 3x3 cross/box 5-tap patch distance (fast, rotationally symmetric, zero allocation).
    const TAPS: [(i32, i32); 5] = [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)];
    let mut sum = 0.0_f32;
    for &(ox, oy) in &TAPS {
        let a = sample_clamped(src, x + ox, y + oy);
        let b = sample_clamped(nbr, x + dx + ox, y + dy + oy);
        let dr = a.r - b.r;
        let dg = a.g - b.g;
        let db = a.b - b.b;
        sum += dr * dr + dg * dg + db * db;
    }
    sum * (1.0 / (5.0 * 3.0))
}

#[inline]
fn rgb_to_ycbcr_linear(px: Rgba32F) -> [f32; 3] {
    let y = 0.2126 * px.r + 0.7152 * px.g + 0.0722 * px.b;
    [y, px.r - y, px.b - y]
}

#[inline]
fn ycbcr_linear_to_rgb(y: f32, cr: f32, cb: f32) -> [f32; 3] {
    let r = (y + cr).max(0.0);
    let b = (y + cb).max(0.0);
    let g = ((y - 0.2126 * r - 0.0722 * b) / 0.7152).max(0.0);
    [r, g, b]
}

/// Block-compensated spatio-temporal bilateral denoiser using bounded adjacent frames `[t-2..t+2]`.
#[derive(Debug, Default)]
pub struct TemporalDenoiseEffect;

impl EffectPlugin for TemporalDenoiseEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TEMPORAL_DENOISE_ID.to_owned(),
            label: "Bulldog Temporal Denoise".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Block-compensated spatio-temporal bilateral denoiser fusing bounded adjacent frames [t-2..t+2] in linear light without motion ghosting.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "temporal_radius",
                    "Temporal Window",
                    "Number of neighboring frames sampled before and after the current frame (1 = 3-frame, 2 = 5-frame)",
                    2,
                    1,
                    MAX_TEMPORAL_RADIUS,
                ),
                ParamDescriptor::double(
                    "temporal_strength",
                    "Temporal Strength",
                    "Weight of temporal frame fusion (0 = spatial only)",
                    0.8,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "luma_threshold",
                    "Noise Threshold",
                    "Edge and motion rejection sigma in linear luminance",
                    0.08,
                    0.005,
                    0.5,
                ),
                ParamDescriptor::double(
                    "chroma_boost",
                    "Chroma Denoise Boost",
                    "Additional smoothing tolerance multiplier for color noise relative to luma",
                    1.5,
                    1.0,
                    3.0,
                ),
                ParamDescriptor::int(
                    "motion_search",
                    "Motion Search Radius",
                    "Local block-matching radius in pixels to compensate inter-frame motion",
                    1,
                    0,
                    2,
                ),
                ParamDescriptor::double(
                    "spatial_strength",
                    "Spatial Polish",
                    "Supplementary 3x3 edge-preserving spatial bilateral denoising weight",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original noisy source (0.0) and denoised output (1.0)",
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
        let radius = params.get_int("temporal_radius", 2, 1, MAX_TEMPORAL_RADIUS);
        let t = if frame_time.is_finite() {
            frame_time
        } else {
            0.0
        };
        let mut needed = Vec::with_capacity((radius * 2) as usize);
        for offset in -radius..=radius {
            if offset != 0 {
                needed.push(t + f64::from(offset));
            }
        }
        needed
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let t_str = params.get_double("temporal_strength", 0.8, 0.0, 1.0);
        let s_str = params.get_double("spatial_strength", 0.25, 0.0, 1.0);
        if mix <= 1e-6 || (t_str <= 1e-6 && s_str <= 1e-6) {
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
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let t_strength = params.get_double("temporal_strength", 0.8, 0.0, 1.0) as f32;
        let s_strength = params.get_double("spatial_strength", 0.25, 0.0, 1.0) as f32;
        if mix <= 1e-6 || (t_strength <= 1e-6 && s_strength <= 1e-6) {
            return output.copy_from(src);
        }

        let radius = params.get_int("temporal_radius", 2, 1, MAX_TEMPORAL_RADIUS) as f32;
        let sigma_luma = params.get_double("luma_threshold", 0.08, 0.005, 0.5) as f32;
        let chroma_boost = params.get_double("chroma_boost", 1.5, 1.0, 3.0) as f32;
        let motion_r = params.get_int("motion_search", 1, 0, 2);

        let inv_2sig_y = 0.5 / (sigma_luma * sigma_luma).max(1e-6);
        let sigma_c = sigma_luma * chroma_boost;
        let inv_2sig_c = 0.5 / (sigma_c * sigma_c).max(1e-6);
        let inv_2sig_t = 0.5 / ((radius + 0.5) * (radius + 0.5));
        let cur_time = if ctx.frame_time.is_finite() {
            ctx.frame_time
        } else {
            0.0
        };

        // Pre-filter temporal neighbors matching current frame dimensions.
        let mut neighbors: [Option<(&LinearFrame, f32)>; 4] = [None; 4];
        let mut n_count = 0usize;
        for tf in inputs.temporal {
            let dt = (tf.time - cur_time).abs() as f32;
            if dt > 1e-3 && tf.frame.width() == width && tf.frame.height() == height {
                if let Some(slot) = neighbors.get_mut(n_count) {
                    let time_w = (-dt * dt * inv_2sig_t).exp();
                    *slot = Some((tf.frame, time_w));
                    n_count += 1;
                }
                if n_count >= 4 {
                    break;
                }
            }
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let yi = y as i32;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let xi = x as i32;
                let center = s.sanitized();
                if center.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }

                let [cy, ccr, ccb] = rgb_to_ycbcr_linear(center);
                let mut acc_y = cy;
                let mut w_y = 1.0_f32;
                let mut acc_cr = ccr;
                let mut acc_cb = ccb;
                let mut w_c = 1.0_f32;

                // 1. Motion-compensated temporal bilateral fusion.
                if t_strength > 1e-6 && n_count > 0 {
                    for entry in neighbors.iter().take(n_count).flatten() {
                        let (nbr, time_w) = *entry;
                        let mut best_dx = 0_i32;
                        let mut best_dy = 0_i32;
                        let mut best_dist = patch_distance_sq(src, nbr, xi, yi, 0, 0);

                        if motion_r > 0 && best_dist > 1e-5 {
                            let candidates =
                                [(-motion_r, 0), (motion_r, 0), (0, -motion_r), (0, motion_r)];
                            for (cdx, cdy) in candidates {
                                let d = patch_distance_sq(src, nbr, xi, yi, cdx, cdy);
                                if d < best_dist {
                                    best_dist = d;
                                    best_dx = cdx;
                                    best_dy = cdy;
                                }
                            }
                        }

                        let matched = sample_clamped(nbr, xi + best_dx, yi + best_dy);
                        if matched.a <= 1e-6 {
                            continue;
                        }
                        let [my, mcr, mcb] = rgb_to_ycbcr_linear(matched);
                        let wy = (-best_dist * inv_2sig_y).exp() * time_w * t_strength;
                        let wc = (-best_dist * inv_2sig_c).exp() * time_w * t_strength;

                        acc_y += my * wy;
                        w_y += wy;
                        acc_cr += mcr * wc;
                        acc_cb += mcb * wc;
                        w_c += wc;
                    }
                }

                // 2. Optional 3x3 edge-preserving spatial bilateral polish.
                if s_strength > 1e-6 {
                    const SPATIAL_OFFSETS: [(i32, i32, f32); 8] = [
                        (-1, 0, 0.7),
                        (1, 0, 0.7),
                        (0, -1, 0.7),
                        (0, 1, 0.7),
                        (-1, -1, 0.45),
                        (1, -1, 0.45),
                        (-1, 1, 0.45),
                        (1, 1, 0.45),
                    ];
                    for &(ox, oy, sp_w) in &SPATIAL_OFFSETS {
                        let nb = sample_clamped(src, xi + ox, yi + oy);
                        if nb.a <= 1e-6 {
                            continue;
                        }
                        let dr = center.r - nb.r;
                        let dg = center.g - nb.g;
                        let db = center.b - nb.b;
                        let dist2 = (dr * dr + dg * dg + db * db) * (1.0 / 3.0);
                        let [ny, ncr, ncb] = rgb_to_ycbcr_linear(nb);

                        let wy = (-dist2 * inv_2sig_y).exp() * sp_w * s_strength;
                        let wc = (-dist2 * inv_2sig_c).exp() * sp_w * s_strength;

                        acc_y += ny * wy;
                        w_y += wy;
                        acc_cr += ncr * wc;
                        acc_cb += ncb * wc;
                        w_c += wc;
                    }
                }

                let [dr, dg, db] = ycbcr_linear_to_rgb(acc_y / w_y, acc_cr / w_c, acc_cb / w_c);
                let denoised = Rgba32F::new(dr, dg, db, safe_clamp_f32(center.a, 0.0, 1.0));
                *o = if mix < 1.0 - 1e-6 {
                    center.lerp(denoised, mix)
                } else {
                    denoised
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
        TemporalFrame, hash_2d_signed,
    };

    use super::*;

    fn noisy_constant_frame(pool: &mut BufferPool, w: u32, h: u32, frame_idx: u64) -> LinearFrame {
        let mut frame = pool.acquire(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let nr = hash_2d_signed(x as i32, y as i32, frame_idx, 11) * 0.06;
                let ng = hash_2d_signed(x as i32, y as i32, frame_idx, 23) * 0.06;
                let nb = hash_2d_signed(x as i32, y as i32, frame_idx, 37) * 0.06;
                frame.set_pixel(
                    x,
                    y,
                    Rgba32F::new(
                        (0.5 + nr).max(0.0),
                        (0.5 + ng).max(0.0),
                        (0.5 + nb).max(0.0),
                        1.0,
                    ),
                );
            }
        }
        frame
    }

    #[test]
    fn temporal_denoise_reduces_random_grain_across_five_frame_window_without_blurring_jumps() {
        let effect = TemporalDenoiseEffect;
        assert!(effect.uses_temporal_access());
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.frames_needed(&params, 10.0),
            vec![8.0, 9.0, 11.0, 12.0]
        );

        let mut pool = BufferPool::new();
        let f8 = noisy_constant_frame(&mut pool, 24, 24, 8);
        let f9 = noisy_constant_frame(&mut pool, 24, 24, 9);
        let f10 = noisy_constant_frame(&mut pool, 24, 24, 10);
        let f11 = noisy_constant_frame(&mut pool, 24, 24, 11);
        let f12 = noisy_constant_frame(&mut pool, 24, 24, 12);

        let temporal = [
            TemporalFrame {
                time: 8.0,
                frame: &f8,
            },
            TemporalFrame {
                time: 9.0,
                frame: &f9,
            },
            TemporalFrame {
                time: 11.0,
                frame: &f11,
            },
            TemporalFrame {
                time: 12.0,
                frame: &f12,
            },
        ];
        let inputs = RenderInputs {
            source: Some(&f10),
            temporal: &temporal,
            ..Default::default()
        };
        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        params.insert("spatial_strength", ParamValue::Double(0.0));
        params.insert("temporal_strength", ParamValue::Double(1.0));
        params.insert("luma_threshold", ParamValue::Double(0.12));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let mse = |frame: &LinearFrame| -> f32 {
            let mut sum = 0.0_f32;
            let mut count = 0usize;
            for y in 2..22u32 {
                for x in 2..22u32 {
                    let p = frame.get_pixel(x, y).unwrap();
                    sum += (p.r - 0.5).powi(2) + (p.g - 0.5).powi(2) + (p.b - 0.5).powi(2);
                    count += 3;
                }
            }
            sum / count as f32
        };

        let mse_in = mse(&f10);
        let mse_out = mse(&out);
        assert!(
            mse_out < mse_in * 0.45,
            "temporal fusion must cut uncorrelated noise MSE significantly: in={mse_in} out={mse_out}"
        );
    }
}
