//! **Bulldog Atmosphere Mist** — Optical camera diffusion & soft highlight mist filter.
//!
//! Emulates physical optical diffusion glass (pro-mist / soft net) in linear HDR light:
//! blooms luminous highlights softly and gently lifts shadow contrast while preserving
//! crisp core micro-detail.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Atmosphere Mist effect.
pub const ATMOSPHERE_MIST_ID: &str = "br.com.bulldog.complements.sapphirus.atmosphere_mist";

/// Optical diffusion mist filter in linear light.
#[derive(Debug, Default)]
pub struct AtmosphereMistEffect;

impl AtmosphereMistEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let strength = params.get_double("strength", 0.45, 0.0, 1.0);
        let radius = params.get_double("radius", 0.03, 0.0, 0.18);
        if strength <= 1e-6 || radius <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for AtmosphereMistEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ATMOSPHERE_MIST_ID.to_owned(),
            label: "Bulldog Atmosphere Mist".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Optical camera diffusion glass emulation that softly blooms highlights and veils harsh contrast while preserving core sharpness."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "strength",
                    "Mist Strength",
                    "Master optical diffusion glass density (0.0 = off, 1.0 = heavy mist)",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Diffusion Radius",
                    "Optical scatter radius normalized to the shorter frame dimension",
                    0.03,
                    0.0,
                    0.18,
                ),
                ParamDescriptor::double(
                    "highlight_bias",
                    "Highlight Weight",
                    "Concentrates optical bloom toward bright light sources rather than midtones",
                    0.6,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "contrast_soften",
                    "Shadow Veil",
                    "Subtle veiling glare lifted into deep shadows from scattered ambient light",
                    0.22,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::rgba(
                    "mist_tint",
                    "Warmth Tint",
                    "Subtle spectral tint applied to the diffused optical veil",
                    [1.0, 0.97, 0.94, 1.0],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let strength = params.get_double("strength", 0.45, 0.0, 1.0);
        let radius = params.get_double("radius", 0.03, 0.0, 0.18);
        if strength <= 1e-6 || radius <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::radius_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::radius_padding(render_window, params);
        render_window.expand(pad, pad)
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
        let strength = params.get_double("strength", 0.45, 0.0, 1.0) as f32;
        let radius_norm = params.get_double("radius", 0.03, 0.0, 0.18);
        let hi_bias = params.get_double("highlight_bias", 0.6, 0.0, 1.0) as f32;
        let shadow_veil = params.get_double("contrast_soften", 0.22, 0.0, 0.8) as f32;
        let tint = params.get_rgba("mist_tint", [1.0, 0.97, 0.94, 1.0]);

        let width = src.width();
        let height = src.height();
        let radius_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        if strength <= 1e-6 || radius_px == 0 {
            return output.copy_from(src);
        }

        output.resize_clear(width, height)?;
        let mut weighted = pool.acquire(width, height)?;
        let mut diffused = pool.acquire(width, height)?;

        let res = (|| -> CoreResult<()> {
            let src_px = src.pixels();
            let w_usize = width as usize;

            // Build highlight-weighted emitter frame for physical mist halation.
            render_rows_parallel(&mut weighted, ctx.abort, |y, row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_px.get(start..start + w_usize) {
                    for (sp, dp) in s_row.iter().zip(row.iter_mut()) {
                        let p = sp.sanitized();
                        let luma = p.luma_rec709().max(0.0);
                        let hi_w =
                            (1.0 - hi_bias) + hi_bias * safe_div_f32(luma, luma + 0.35, 0.0) * 1.45;
                        *dp = Rgba32F::new(p.r * hi_w, p.g * hi_w, p.b * hi_w, p.a);
                    }
                }
            })?;

            let mut scratch = pool.acquire(width, height)?;
            let blur_res =
                gaussian_approx_blur(&weighted, &mut diffused, &mut scratch, radius_px, ctx.abort);
            pool.release(scratch);
            blur_res?;

            let diff_px = diffused.pixels();
            let bloom_gain = strength * 0.68;
            let veil_gain = strength * shadow_veil * 0.45;

            render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                let Some(s_row) = src_px.get(start..start + w_usize) else {
                    return;
                };
                let Some(d_row) = diff_px.get(start..start + w_usize) else {
                    return;
                };

                for ((sp, dp), dst) in s_row.iter().zip(d_row.iter()).zip(out_row.iter_mut()) {
                    let base = sp.sanitized();
                    let d = dp.sanitized();

                    // Screen-like optical bloom preserves crisp underlying detail while blooming lights.
                    let mr = d.r * tint[0];
                    let mg = d.g * tint[1];
                    let mb = d.b * tint[2];

                    let mix_ch = |s: f32, m: f32| -> f32 {
                        let soft_screen =
                            s + m * bloom_gain * (1.0 - safe_clamp_f32(s * 0.45, 0.0, 0.75));
                        // Veiling glare lifts deep shadows subtly toward local scattered mist.
                        let shadow_factor = 1.0 - safe_clamp_f32(s * 2.5, 0.0, 1.0);
                        (soft_screen + m * veil_gain * shadow_factor).max(0.0)
                    };

                    let out_a = safe_clamp_f32(base.a.max(d.a * strength * 0.5), 0.0, 1.0);
                    if out_a <= 1e-6 {
                        *dst = Rgba32F::TRANSPARENT;
                    } else {
                        *dst = Rgba32F::new(
                            mix_ch(base.r, mr),
                            mix_ch(base.g, mg),
                            mix_ch(base.b, mb),
                            out_a,
                        );
                    }
                }
            })
        })();

        pool.release(weighted);
        pool.release(diffused);
        res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectI};
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn atmosphere_mist_blooms_highlights_and_expands_rod() {
        let effect = AtmosphereMistEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 200.0, 100.0), &params, 0.0);
        assert!(rod.width() > 200.0);

        params.insert("strength", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("strength", ParamValue::Double(0.8));
        params.insert("radius", ParamValue::Double(0.08));
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::new(0.02, 0.02, 0.02, 1.0);
        }
        for y in 14..18 {
            for x in 14..18 {
                src.set_pixel(x, y, Rgba32F::new(2.5, 2.2, 1.8, 1.0));
            }
        }
        let mut out = LinearFrame::try_new(32, 32).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render");

        let halo = out.get_pixel(12, 16).expect("halo").r;
        let far = out.get_pixel(1, 1).expect("far").r;
        assert!(halo > far + 0.04, "halo={halo} far={far}");
    }
}
