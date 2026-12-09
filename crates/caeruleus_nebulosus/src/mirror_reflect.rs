//! **Bulldog Mirror Reflect** — Glossy floor/surface reflection with vertical falloff and blur.
//!
//! Reflects the source image below a configurable floor horizon line with exponential distance
//! attenuation, optional horizontal perspective skew, and progressive distance softening.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Mirror Reflect utility.
pub const MIRROR_REFLECT_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.mirror_reflect";

/// Glossy floor/surface reflection utility with distance fade, skew, and progressive blur.
#[derive(Debug, Default)]
pub struct MirrorReflectEffect;

impl EffectPlugin for MirrorReflectEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MIRROR_REFLECT_ID.to_owned(),
            label: "Bulldog Mirror Reflect".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Synthesizes a glossy floor or water reflection beneath a movable horizon line with opacity falloff, perspective slant, and progressive distance blur."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "horizon",
                    "Floor Horizon",
                    "Normalized vertical position of the reflective floor plane (0 = bottom, 1 = top)",
                    0.35,
                    0.0,
                    0.95,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Reflection Strength",
                    "Peak reflection opacity right along the floor horizon (0.0 = bypass)",
                    0.65,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "falloff",
                    "Fade Distance",
                    "Vertical decay span of the reflection below the horizon",
                    0.32,
                    0.02,
                    1.0,
                ),
                ParamDescriptor::double(
                    "blur",
                    "Distance Blur",
                    "Maximum linear optical blur reached far from the reflection horizon",
                    0.014,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "slant",
                    "Perspective Slant",
                    "Horizontal perspective shear increasing with distance from the horizon",
                    0.0,
                    -0.6,
                    0.6,
                ),
                ParamDescriptor::double(
                    "scale_y",
                    "Vertical Stretch",
                    "Vertical foreshortening scale of the reflected image",
                    1.0,
                    0.3,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Surface Tint",
                    "Linear reflectance color multiplier of the floor surface",
                    [0.92, 0.96, 1.0, 1.0],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0);
        let horizon = params.get_double("horizon", 0.35, 0.0, 0.95);
        if opacity <= 1e-6 || horizon <= 1e-6 {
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
        let horizon = params.get_double("horizon", 0.35, 0.0, 0.95) as f32;
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0) as f32;
        let falloff = params.get_double("falloff", 0.32, 0.02, 1.0) as f32;
        let blur_norm = params.get_double("blur", 0.014, 0.0, 0.08);
        let slant = params.get_double("slant", 0.0, -0.6, 0.6) as f32;
        let scale_y = params.get_double("scale_y", 1.0, 0.3, 2.0) as f32;
        let [tr, tg, tb, _] = params.get_rgba("tint", [0.92, 0.96, 1.0, 1.0]);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 || horizon <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let blur_px = normalized_radius_to_pixels(blur_norm, width, height, MAX_BLUR_RADIUS_PX);
        let blurred_opt = if blur_px > 0 {
            let mut dst = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let res = gaussian_approx_blur(src, &mut dst, &mut scratch, blur_px, ctx.abort);
            pool.release(scratch);
            if let Err(err) = res {
                pool.release(dst);
                return Err(err);
            }
            Some(dst)
        } else {
            None
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let inv_scale_y = safe_div_f32(1.0, scale_y, 1.0);

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            // OFX Y-up: v = 0 is bottom, v = 1 is top. Reflection appears below horizon (v < horizon).
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            if v >= horizon {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = s.sanitized();
                }
                return;
            }

            let dist = horizon - v;
            let fade_t = safe_clamp_f32(1.0 - dist / falloff, 0.0, 1.0);
            let refl_weight = fade_t * fade_t * opacity;
            let blur_t = safe_clamp_f32(dist / falloff, 0.0, 1.0);
            let src_v = horizon + dist * inv_scale_y;

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if refl_weight <= 1e-5 || src_v > 1.0 {
                    *o = clean;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;
                let su = u + (u - 0.5) * slant * dist * 2.0;
                if !(0.0..=1.0).contains(&su) {
                    *o = clean;
                    continue;
                }

                let sharp = src.sample_bilinear(su, src_v, false).sanitized();
                let sampled = if let Some(blur_buf) = blurred_opt.as_ref() {
                    let soft = blur_buf.sample_bilinear(su, src_v, false).sanitized();
                    sharp.lerp(soft, blur_t)
                } else {
                    sharp
                };

                let refl = Rgba32F::new(
                    sampled.r.max(0.0) * tr.max(0.0),
                    sampled.g.max(0.0) * tg.max(0.0),
                    sampled.b.max(0.0) * tb.max(0.0),
                    safe_clamp_f32(sampled.a * refl_weight, 0.0, 1.0),
                );
                *o = refl.over(clean);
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
    fn mirror_reflect_mirrors_upper_half_onto_floor_and_respects_identity() {
        let effect = MirrorReflectEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        // 24x32 frame: top half bright red (y >= 16), bottom half black (y < 16).
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..24u32 {
                let px = if y >= 16 {
                    Rgba32F::new(0.9, 0.1, 0.1, 1.0)
                } else {
                    Rgba32F::BLACK
                };
                src.set_pixel(x, y, px);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 32),
            rod: RectD::new(0.0, 0.0, 24.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("horizon", ParamValue::Double(0.5));
        active.insert("opacity", ParamValue::Double(0.8));
        active.insert("falloff", ParamValue::Double(0.45));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Near below horizon (y=14) shows strong red reflection fading toward bottom (y=4).
        let near = out.get_pixel(12, 14).unwrap();
        let far = out.get_pixel(12, 4).unwrap();
        assert!(near.r > 0.45 && near.r > far.r, "near={near:?} far={far:?}");
    }
}
