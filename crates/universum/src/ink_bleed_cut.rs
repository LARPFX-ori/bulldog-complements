//! **Bulldog Ink Bleed Cut** — Organic spreading liquid-ink blot transition.
//!
//! Reveals the incoming clip through a domain-warped multi-octave fBm ink-bloom mask with
//! a rich wet-ink darkened perimeter halo expanding organically across the frame.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Ink Bleed Cut transition.
pub const INK_BLEED_CUT_ID: &str = "br.com.bulldog.complements.universum.ink_bleed_cut";

/// Organic liquid-ink bloom transition driven by domain-warped fBm.
#[derive(Debug, Default)]
pub struct InkBleedCutTransition;

#[inline]
fn value_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - xi as f32;
    let fy = y - yi as f32;
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);

    let n00 = hash_2d_signed(xi, yi, seed, 23) * 0.5 + 0.5;
    let n10 = hash_2d_signed(xi + 1, yi, seed, 23) * 0.5 + 0.5;
    let n01 = hash_2d_signed(xi, yi + 1, seed, 23) * 0.5 + 0.5;
    let n11 = hash_2d_signed(xi + 1, yi + 1, seed, 23) * 0.5 + 0.5;

    let nx0 = n00 + (n10 - n00) * sx;
    let nx1 = n01 + (n11 - n01) * sx;
    nx0 + (nx1 - nx0) * sy
}

#[inline]
fn fbm_2d(mut x: f32, mut y: f32, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    let mut norm = 0.0_f32;
    for oct in 0..5u64 {
        sum += value_noise_2d(x, y, seed.wrapping_add(oct.wrapping_mul(0x9E37))) * amp;
        norm += amp;
        let nx = x * 1.66 - y * 1.12 + 2.3;
        let ny = x * 1.12 + y * 1.66 - 1.9;
        x = nx;
        y = ny;
        amp *= 0.5;
    }
    safe_div_f32(sum, norm, 0.5)
}

impl EffectPlugin for InkBleedCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: INK_BLEED_CUT_ID.to_owned(),
            label: "Bulldog Ink Bleed Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Organic liquid-ink bloom transition driven by domain-warped fractal noise with a tinted wet-edge feather."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress (0.0 = SourceFrom, 1.0 = SourceTo)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::point2d(
                    "origin",
                    "Bloom Origin",
                    "Normalized drop point from which the ink blot spreads",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Ink Granularity",
                    "Spatial frequency of organic bleeding tendrils",
                    4.2,
                    1.0,
                    14.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Wet Edge Feather",
                    "Soft capillary bleed width at the advancing ink perimeter",
                    0.09,
                    0.01,
                    0.35,
                ),
                ParamDescriptor::double(
                    "edge_ink",
                    "Wet Rim Depth",
                    "Opacity of the tinted wet-ink rim along the transition boundary",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "ink_color",
                    "Rim Ink Color",
                    "Linear tint of the capillary wet-ink edge",
                    [0.04, 0.05, 0.08, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic ink blot morphology seed",
                    19,
                    0,
                    10_000,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        let width = from_img.width().max(to_img.width());
        let height = from_img.height().max(to_img.height());
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        if progress <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = from_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }
        if progress >= 1.0 - 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = to_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }

        let [ox, oy] = params.get_point2d("origin", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let scale = params.get_double("scale", 4.2, 1.0, 14.0) as f32;
        let softness = params.get_double("softness", 0.09, 0.01, 0.35) as f32;
        let edge_ink = params.get_double("edge_ink", 0.55, 0.0, 1.0) as f32;
        let [ir, ig, ib, _] = params.get_rgba("ink_color", [0.04, 0.05, 0.08, 1.0]);
        let seed = params.get_int("seed", 19, 0, 10_000) as u64;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let max_dist = (aspect.max(1.0)).hypot(1.0);
        let thresh = -softness + progress * (1.0 + 2.0 * softness);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let dx = (u - ox) * aspect;
                let dy = v - oy;
                let radial = safe_clamp_f32(dx.hypot(dy) / max_dist, 0.0, 1.0);

                // Domain-warped fBm creates natural capillary tendrils.
                let px = u * aspect * scale;
                let py = v * scale;
                let wx = fbm_2d(px, py, seed ^ 0x517C) - 0.5;
                let wy = fbm_2d(px + 4.7, py - 2.3, seed ^ 0xD1B5) - 0.5;
                let blot = fbm_2d(px + wx * 1.6, py + wy * 1.6, seed);

                // Combine radial spread from origin with organic fractal ink absorption.
                let field = 0.52 * radial + 0.48 * blot;
                let t = safe_clamp_f32((thresh - field) / softness, 0.0, 1.0);
                let mask = t * t * (3.0 - 2.0 * t);

                let from_px = from_img.sample_bilinear(u, v, true).sanitized();
                let to_px = to_img.sample_bilinear(u, v, true).sanitized();

                let mut mixed = from_px
                    .premultiply()
                    .lerp(to_px.premultiply(), mask)
                    .unpremultiply();

                // Wet capillary ink rim peaks right along mask == 0.5.
                let rim = 4.0 * mask * (1.0 - mask) * edge_ink;
                if rim > 1e-5 {
                    let ink_px = Rgba32F::new(ir.max(0.0), ig.max(0.0), ib.max(0.0), mixed.a);
                    mixed = mixed.lerp(ink_px, rim);
                }

                *o = mixed;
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

    #[test]
    fn ink_bleed_cut_spreads_from_origin_deterministically_and_respects_endpoints() {
        let effect = InkBleedCutTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 24).unwrap();
        let mut to = pool.acquire(32, 24).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.2, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.8, 0.9, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 24),
            rod: RectD::new(0.0, 0.0, 32.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();

        p.insert("Transition", ParamValue::Double(0.45));
        effect
            .render(&inputs, &mut out_a, &p, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &p, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);
        // Center origin blooms into cyan To while far corner remains warm From.
        assert!(out_a.get_pixel(16, 12).unwrap().b > out_a.get_pixel(0, 0).unwrap().b);
    }
}
