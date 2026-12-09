//! **Bulldog Pencil Hatch** — Procedural graphite, charcoal, and colored-pencil cross-hatch sketch.
//!
//! Renders resolution-independent multi-angle cross-hatching driven by perceptual shadow
//! darkness, Sobel edge outlines, and organic paper tooth grain in linear light.

use core::f32::consts::{FRAC_1_SQRT_2, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Pencil Hatch filter.
pub const PENCIL_HATCH_ID: &str = "br.com.bulldog.complements.universum.pencil_hatch";

/// Procedural graphite, charcoal, and colored-pencil cross-hatch sketch filter.
#[derive(Debug, Default)]
pub struct PencilHatchEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn value_noise_2d(u: f32, v: f32, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let tx = smoothstep(0.0, 1.0, u - fx);
    let ty = smoothstep(0.0, 1.0, v - fy);

    let h00 = hash_2d(ix, iy, 0, seed);
    let h10 = hash_2d(ix.wrapping_add(1), iy, 0, seed);
    let h01 = hash_2d(ix, iy.wrapping_add(1), 0, seed);
    let h11 = hash_2d(ix.wrapping_add(1), iy.wrapping_add(1), 0, seed);

    let top = h00 + (h10 - h00) * tx;
    let bot = h01 + (h11 - h01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn hatch_stroke(coord: f32, along: f32, freq: f32, wobble: f32, thickness: f32, seed: u64) -> f32 {
    let w = (value_noise_2d(along * 4.5, coord * 2.0, seed) - 0.5) * wobble;
    let phase = (coord * freq + w) * TAU;
    let wave = 0.5 + 0.5 * phase.sin();
    // Broken pencil tooth along stroke length for authentic graphite texture.
    let tooth = 0.65
        + 0.35
            * value_noise_2d(
                along * freq * 0.45,
                coord * freq * 0.15,
                seed.wrapping_add(59),
            );
    smoothstep(1.0 - thickness, 1.0, wave) * tooth
}

impl EffectPlugin for PencilHatchEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PENCIL_HATCH_ID.to_owned(),
            label: "Bulldog Pencil Hatch".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Procedural graphite pencil, charcoal, and colored-pencil cross-hatch sketch with Sobel edge contours and textured paper tooth."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "style",
                    "Medium Style",
                    "Sketching medium (Graphite, Charcoal, or Colored Pencil)",
                    0,
                    &["Graphite Pencil", "Charcoal Sketch", "Colored Pencil"],
                ),
                ParamDescriptor::double(
                    "stroke_density",
                    "Hatch Density",
                    "Resolution-independent hatching line density across the frame",
                    32.0,
                    8.0,
                    80.0,
                ),
                ParamDescriptor::double(
                    "contour_strength",
                    "Contour Strength",
                    "Darkness of hand-drawn outlines along high-contrast edges",
                    0.85,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "shadow_depth",
                    "Shadow Cross-Hatch",
                    "Intensity of layered cross-hatching in midtones and shadows",
                    1.0,
                    0.2,
                    2.0,
                ),
                ParamDescriptor::double(
                    "paper_grain",
                    "Paper Tooth",
                    "Subtle organic paper fiber texture modulated across strokes",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "paper_color",
                    "Paper Color",
                    "Base color of the sketch paper",
                    [0.94, 0.90, 0.82, 1.0],
                ),
                ParamDescriptor::rgba(
                    "ink_color",
                    "Lead / Charcoal Color",
                    "Pigment color used for graphite and charcoal strokes",
                    [0.09, 0.10, 0.13, 1.0],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original frame",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Paper Seed",
                    "Deterministic seed for paper fiber tooth and hand wobble",
                    31,
                    0,
                    9999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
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
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let style = params.get_choice("style", 0, 3);
        let stroke_density = params.get_double("stroke_density", 32.0, 8.0, 80.0) as f32;
        let contour_strength = params.get_double("contour_strength", 0.85, 0.0, 2.0) as f32;
        let shadow_depth = params.get_double("shadow_depth", 1.0, 0.2, 2.0) as f32;
        let paper_grain = params.get_double("paper_grain", 0.35, 0.0, 1.0) as f32;
        let paper_col = params.get_rgba("paper_color", [0.94, 0.90, 0.82, 1.0]);
        let ink_col = params.get_rgba("ink_color", [0.09, 0.10, 0.13, 1.0]);
        let seed = params.get_int("seed", 31, 0, 9999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_ref = safe_div_f32(1.0, ref_dim, 0.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);

        // Resolution-independent edge-detection step (~1/420th of shorter side).
        let edge_step = (0.0024 * ref_dim).max(1.0);
        let eu = edge_step * inv_w;
        let ev = edge_step * inv_h;

        let charcoal_thick = if style == 1 { 0.56_f32 } else { 0.36_f32 };
        let wobble = if style == 1 { 0.48_f32 } else { 0.24_f32 };
        let pr = paper_col[0].max(0.0);
        let pg = paper_col[1].max(0.0);
        let pb = paper_col[2].max(0.0);
        let ir = ink_col[0].max(0.0);
        let ig = ink_col[1].max(0.0);
        let ib = ink_col[2].max(0.0);

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = (y as f32 + 0.5) * inv_ref;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                if base.a <= 1e-6 {
                    *dst = Rgba32F::TRANSPARENT;
                    continue;
                }

                let u = (x as f32 + 0.5) * inv_w;
                let px = (x as f32 + 0.5) * inv_ref;

                // Perceptual luminance for human-tuned sketch tonal response.
                let lin_y = base.luma_rec709().max(0.0);
                let tone = safe_clamp_f32(lin_y.powf(1.0 / 2.2), 0.0, 1.0);
                let darkness = safe_clamp_f32((1.0 - tone) * shadow_depth, 0.0, 1.4);

                // Sobel edge gradient on perceptual luminance.
                let sample_p = |su: f32, sv: f32| -> f32 {
                    src.sample_bilinear(su, sv, true)
                        .luma_rec709()
                        .max(0.0)
                        .powf(1.0 / 2.2)
                };
                let gx = sample_p(u + eu, v) - sample_p(u - eu, v);
                let gy = sample_p(u, v + ev) - sample_p(u, v - ev);
                let edge_mag = gx.hypot(gy);
                let contour = safe_clamp_f32(edge_mag * 3.8 * contour_strength, 0.0, 1.0);

                // Three layered cross-hatching angles: +45 deg (midtones), -45 deg (shadows), horizontal (deep darks).
                let eff_thick = (charcoal_thick + darkness * 0.34).min(0.86);
                let d1 = (px + py) * FRAC_1_SQRT_2;
                let a1 = (px - py) * FRAC_1_SQRT_2;
                let h1 = hatch_stroke(
                    d1,
                    a1,
                    stroke_density,
                    wobble,
                    eff_thick,
                    seed.wrapping_add(11),
                ) * smoothstep(0.14, 0.45, darkness);
                let h2 = hatch_stroke(
                    a1,
                    d1,
                    stroke_density * 0.92,
                    wobble,
                    eff_thick,
                    seed.wrapping_add(37),
                ) * smoothstep(0.38, 0.72, darkness);
                let h3 = hatch_stroke(
                    py,
                    px,
                    stroke_density * 0.78,
                    wobble * 1.2,
                    (eff_thick * 1.08).min(0.90),
                    seed.wrapping_add(83),
                ) * smoothstep(0.62, 0.96, darkness);

                let grain_n = value_noise_2d(px * 95.0, py * 95.0, seed.wrapping_add(149));
                let tooth = 1.0 - paper_grain * 0.40 * (1.0 - grain_n);

                let hatch_ink =
                    safe_clamp_f32((h1 * 0.72 + h2 * 0.68 + h3 * 0.64) * tooth, 0.0, 1.0);
                let deep_fill = if style == 1 {
                    smoothstep(0.42, 0.92, darkness) * 0.78 * tooth
                } else {
                    smoothstep(0.48, 0.98, darkness) * 0.56 * tooth
                };
                let ink_amount =
                    safe_clamp_f32(hatch_ink.max(contour * tooth).max(deep_fill), 0.0, 1.0);

                // Subtle warm paper grain variation.
                let paper_mod = 1.0 + (grain_n - 0.5) * paper_grain * 0.14;
                let p_r = (pr * paper_mod).max(0.0);
                let p_g = (pg * paper_mod).max(0.0);
                let p_b = (pb * paper_mod).max(0.0);

                let (pig_r, pig_g, pig_b) = if style == 2 {
                    // Colored pencil: rich saturated source pigment darkened slightly for pencil lead feel.
                    let boost = 0.85_f32;
                    (
                        (base.r.max(0.0) * boost).min(1.0),
                        (base.g.max(0.0) * boost).min(1.0),
                        (base.b.max(0.0) * boost).min(1.0),
                    )
                } else {
                    (ir, ig, ib)
                };

                let sk_r = p_r + (pig_r - p_r) * ink_amount;
                let sk_g = p_g + (pig_g - p_g) * ink_amount;
                let sk_b = p_b + (pig_b - p_b) * ink_amount;

                *dst = Rgba32F::new(
                    base.r + (sk_r - base.r) * mix,
                    base.g + (sk_g - base.g) * mix,
                    base.b + (sk_b - base.b) * mix,
                    base.a,
                );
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
    fn pencil_hatch_draws_bright_paper_in_highlights_and_dark_hatches_in_shadows() {
        let effect = PencilHatchEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 48u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Left half dark shadow (0.04), right half bright highlight (0.95).
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 0.04 } else { 0.95 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &active,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();

        // Average luminance in hatched left shadow must be significantly darker than clean right paper.
        let mut dark_sum = 0.0_f32;
        let mut light_sum = 0.0_f32;
        for y in 4..(h - 4) {
            for x in 4..(w / 2 - 4) {
                dark_sum += out.get_pixel(x, y).unwrap().luma_rec709();
            }
            for x in (w / 2 + 4)..(w - 4) {
                light_sum += out.get_pixel(x, y).unwrap().luma_rec709();
            }
        }
        assert!(
            light_sum > dark_sum * 1.5,
            "paper highlights should stay much brighter than cross-hatched shadows: light={light_sum} dark={dark_sum}"
        );
    }
}
