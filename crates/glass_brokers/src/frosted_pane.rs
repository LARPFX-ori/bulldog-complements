//! **Bulldog Frosted Pane** — Micro-crystalline frosted glass refraction and diffusion.
//!
//! Combines deterministic high-frequency crystal micro-refraction, soft linear Gaussian
//! optical diffusion, subtle frost sheen, and configurable glass tint.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers Frosted Pane effect.
pub const FROSTED_PANE_ID: &str = "br.com.bulldog.complements.glass_brokers.frosted_pane";

/// Micro-crystalline frosted glass refraction and diffusion filter.
#[derive(Debug, Default)]
pub struct FrostedPaneEffect;

#[inline]
fn smooth_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - xi as f32;
    let fy = y - yi as f32;
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);

    let n00 = hash_2d_signed(xi, yi, seed, 13);
    let n10 = hash_2d_signed(xi + 1, yi, seed, 13);
    let n01 = hash_2d_signed(xi, yi + 1, seed, 13);
    let n11 = hash_2d_signed(xi + 1, yi + 1, seed, 13);

    let nx0 = n00 + (n10 - n00) * sx;
    let nx1 = n01 + (n11 - n01) * sx;
    nx0 + (nx1 - nx0) * sy
}

impl EffectPlugin for FrostedPaneEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FROSTED_PANE_ID.to_owned(),
            label: "Bulldog Frosted Pane".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Etched and frosted glass simulation combining micro-crystal refraction, linear optical blur, and cool frost sheen."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "refraction",
                    "Crystal Refraction",
                    "Micro-refraction scatter amplitude normalized to frame height",
                    0.014,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "grain_scale",
                    "Crystal Fineness",
                    "Spatial frequency of etched glass micro-facets across frame height",
                    140.0,
                    12.0,
                    480.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Diffusion Blur",
                    "Optical diffusion blur radius normalized to the shorter frame dimension",
                    0.012,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "frost_opacity",
                    "Frost Haze",
                    "Subtle milky surface reflection tinted by Glass Color",
                    0.12,
                    0.0,
                    0.6,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Glass Tint",
                    "Linear color tint of the frosted surface haze",
                    [0.86, 0.94, 1.0, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic crystal pattern seed",
                    29,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and frosted glass output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let refr = params.get_double("refraction", 0.014, 0.0, 0.08);
        let soft = params.get_double("softness", 0.012, 0.0, 0.08);
        let haze = params.get_double("frost_opacity", 0.12, 0.0, 0.6);
        if mix <= 1e-6 || (refr <= 1e-6 && soft <= 1e-6 && haze <= 1e-6) {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let refraction = params.get_double("refraction", 0.014, 0.0, 0.08) as f32;
        let grain_scale = params.get_double("grain_scale", 140.0, 12.0, 480.0) as f32;
        let soft_norm = params.get_double("softness", 0.012, 0.0, 0.08);
        let frost_opacity = params.get_double("frost_opacity", 0.12, 0.0, 0.6) as f32;
        let [tr, tg, tb, _] = params.get_rgba("tint", [0.86, 0.94, 1.0, 1.0]);
        let seed = params.get_int("seed", 29, 0, 10_000) as u64;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let blur_px = normalized_radius_to_pixels(soft_norm, width, height, MAX_BLUR_RADIUS_PX);
        let blurred_opt = if blur_px > 0 {
            let mut dst = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let blur_res = gaussian_approx_blur(src, &mut dst, &mut scratch, blur_px, ctx.abort);
            pool.release(scratch);
            if let Err(err) = blur_res {
                pool.release(dst);
                return Err(err);
            }
            Some(dst)
        } else {
            None
        };

        let sample_src = blurred_opt.as_ref().unwrap_or(src);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let refr_u = safe_div_f32(refraction, aspect, refraction);

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let gy = v * grain_scale;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;
                let gx = u * aspect * grain_scale;

                let nx = smooth_noise_2d(gx, gy, seed)
                    + 0.45 * smooth_noise_2d(gx * 2.3 + 11.7, gy * 2.3 - 5.1, seed ^ 0x517C);
                let ny = smooth_noise_2d(gx + 31.3, gy - 19.7, seed ^ 0x9E37)
                    + 0.45 * smooth_noise_2d(gx * 2.3 - 7.3, gy * 2.3 + 13.9, seed ^ 0xBF58);

                let su = safe_clamp_f32(u + nx * refr_u, 0.0, 1.0);
                let sv = safe_clamp_f32(v + ny * refraction, 0.0, 1.0);
                let refr_px = sample_src.sample_bilinear(su, sv, true).sanitized();

                // Subtle specular micro-glint + milky frost haze.
                let sheen = (nx - ny).max(0.0) * 0.08 * frost_opacity;
                let inv_haze = 1.0 - frost_opacity;
                let fr =
                    (refr_px.r.max(0.0) * inv_haze + tr.max(0.0) * frost_opacity + sheen).max(0.0);
                let fg =
                    (refr_px.g.max(0.0) * inv_haze + tg.max(0.0) * frost_opacity + sheen).max(0.0);
                let fb =
                    (refr_px.b.max(0.0) * inv_haze + tb.max(0.0) * frost_opacity + sheen).max(0.0);

                let frosted = Rgba32F::new(fr, fg, fb, clean.a);
                *o = if mix >= 1.0 - 1e-6 {
                    frosted
                } else {
                    clean.lerp(frosted, mix)
                };
            }
        });

        if let Some(buf) = blurred_opt {
            pool.release(buf);
        }
        comp_res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn frosted_pane_scatters_sharp_edge_deterministically_and_respects_identity() {
        let effect = FrostedPaneEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let v = if x < 16 { 0.0 } else { 1.0 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &active, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);
        assert_ne!(out_a, src);
        // Dark side next to seam receives refracted + hazy energy.
        assert!(out_a.get_pixel(14, 16).unwrap().r > 0.05);
    }
}
