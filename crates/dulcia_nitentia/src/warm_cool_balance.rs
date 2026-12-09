//! **Bulldog Warm-Cool Balance** — Theatrical skin-preserving warm/cool color separation.
//!
//! Protects natural warm/skin hues (~15°–55°) with adjustable warmth while pushing shadows
//! and non-skin background tones toward complementary cool teal/cyan hues in linear light.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Warm-Cool Balance effect.
pub const WARM_COOL_BALANCE_ID: &str =
    "br.com.bulldog.complements.dulcia_nitentia.warm_cool_balance";

/// Theatrical warm-skin vs cool-shadow color separation grade.
#[derive(Debug, Default)]
pub struct WarmCoolBalanceEffect;

#[inline]
fn rgb_to_hue_sat_deg(r: f32, g: f32, b: f32) -> (f32, f32) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    if delta <= 1e-6 || max_c <= 1e-6 {
        return (0.0, 0.0);
    }
    let sat = safe_clamp_f32(delta / max_c, 0.0, 1.0);
    let mut hue = if (max_c - r).abs() <= 1e-6 {
        ((g - b) / delta).rem_euclid(6.0)
    } else if (max_c - g).abs() <= 1e-6 {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    hue *= 60.0;
    (hue, sat)
}

#[inline]
fn circular_hue_dist_deg(a: f32, b: f32) -> f32 {
    let d = (a - b).abs().rem_euclid(360.0);
    d.min(360.0 - d)
}

impl EffectPlugin for WarmCoolBalanceEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: WARM_COOL_BALANCE_ID.to_owned(),
            label: "Bulldog Warm-Cool Balance".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Theatrical warm/cool color separation that protects and enriches natural skin hues while pushing shadows and backgrounds toward cool complementary tones."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "cool_depth",
                    "Cool Shadow Push",
                    "Strength of cool cyan/teal push in shadows and non-skin areas",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "warmth",
                    "Warm Skin Enrichment",
                    "Golden warmth boost applied to protected warm/skin tones and highlights",
                    0.35,
                    -0.5,
                    1.0,
                ),
                ParamDescriptor::double(
                    "skin_protect",
                    "Skin Protection",
                    "How strongly hues around the warm skin band (~30 deg) resist the cool push",
                    0.8,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "cool_balance",
                    "Cool Hue Shift",
                    "Shifts the cool tone between deep cobalt blue (-1.0) and emerald teal (+1.0)",
                    0.2,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Theatrical Contrast",
                    "Optional S-curve tonal punch in linear light",
                    0.18,
                    -0.5,
                    0.8,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and color-separated result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let cool = params.get_double("cool_depth", 0.5, 0.0, 1.0);
        let warmth = params.get_double("warmth", 0.35, -0.5, 1.0);
        let contrast = params.get_double("contrast", 0.18, -0.5, 0.8);
        if cool <= 1e-6 && warmth.abs() <= 1e-6 && contrast.abs() <= 1e-6 {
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
        let cool_depth = params.get_double("cool_depth", 0.5, 0.0, 1.0) as f32;
        let warmth = params.get_double("warmth", 0.35, -0.5, 1.0) as f32;
        let skin_protect = params.get_double("skin_protect", 0.8, 0.0, 1.0) as f32;
        let cool_bal = params.get_double("cool_balance", 0.2, -1.0, 1.0) as f32;
        let contrast = params.get_double("contrast", 0.18, -0.5, 0.8) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        // Cool target channel multipliers: blue-leaning (-1) vs teal-leaning (+1).
        let cool_r = 1.0 - 0.34 * cool_depth;
        let cool_g = 1.0 + (0.04 + 0.16 * cool_bal) * cool_depth;
        let cool_b = 1.0 + (0.28 - 0.08 * cool_bal) * cool_depth;

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(start..start + w_usize) else {
                return;
            };

            for (sp, dst) in s_row.iter().zip(out_row.iter_mut()) {
                let p = sp.sanitized();
                if p.a <= 1e-6 {
                    *dst = Rgba32F::TRANSPARENT;
                    continue;
                }

                let luma = p.luma_rec709().max(0.0);
                let (hue_deg, sat) = rgb_to_hue_sat_deg(p.r.max(0.0), p.g.max(0.0), p.b.max(0.0));

                // Smooth skin-hue affinity centered at 28 deg (bandwidth ~32 deg) with chroma gate.
                let h_dist = circular_hue_dist_deg(hue_deg, 28.0);
                let h_bell = (-((h_dist / 28.0).powi(2))).exp();
                let sat_gate = safe_clamp_f32((sat - 0.06) / 0.25, 0.0, 1.0);
                let skin_mask = safe_clamp_f32(h_bell * sat_gate * skin_protect, 0.0, 1.0);

                // Cool push acts more strongly in shadows/midtones and outside protected skin hues.
                let shadow_w = 1.0 - safe_clamp_f32(luma / 0.9, 0.0, 0.85);
                let cool_w = safe_clamp_f32((1.0 - skin_mask) * (0.45 + 0.55 * shadow_w), 0.0, 1.0);

                // Warm enrichment boosts protected warm/skin hues and upper midtones.
                let hi_w = safe_clamp_f32(luma / (luma + 0.25), 0.0, 1.0);
                let warm_w = safe_clamp_f32(
                    skin_mask * 0.85 + hi_w * 0.25 * (1.0 - cool_w * 0.6),
                    0.0,
                    1.0,
                );

                let mul_r = (1.0 + (cool_r - 1.0) * cool_w) * (1.0 + 0.22 * warmth * warm_w);
                let mul_g = (1.0 + (cool_g - 1.0) * cool_w) * (1.0 + 0.05 * warmth * warm_w);
                let mul_b =
                    (1.0 + (cool_b - 1.0) * cool_w) * (1.0 - 0.20 * warmth * warm_w).max(0.2);

                let mut gr = (p.r * mul_r).max(0.0);
                let mut gg = (p.g * mul_g).max(0.0);
                let mut gb = (p.b * mul_b).max(0.0);

                // Preserve perceptual luminance closely so shadows do not collapse.
                let new_luma = (0.2126 * gr + 0.7152 * gg + 0.0722 * gb).max(1e-6);
                let luma_restore = safe_clamp_f32(safe_div_f32(luma, new_luma, 1.0), 0.65, 1.35);
                let restore_blend = 0.55_f32;
                let norm = 1.0 + (luma_restore - 1.0) * restore_blend;
                gr *= norm;
                gg *= norm;
                gb *= norm;

                // Optional theatrical contrast around 18% middle gray pivot.
                if contrast.abs() > 1e-4 {
                    let pivot = 0.18_f32;
                    let gamma = (1.0 + contrast * 0.65).clamp(0.4, 2.2);
                    let apply_c = |v: f32| {
                        if v <= 0.0 {
                            0.0
                        } else {
                            pivot * (v / pivot).powf(gamma)
                        }
                    };
                    gr = apply_c(gr);
                    gg = apply_c(gg);
                    gb = apply_c(gb);
                }

                let graded = Rgba32F::new(gr, gg, gb, p.a);
                *dst = if mix >= 1.0 - 1e-6 {
                    graded
                } else {
                    p.lerp(graded, mix)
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
    fn warm_cool_balance_separates_skin_from_neutral_shadow() {
        let effect = WarmCoolBalanceEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("mix", ParamValue::Double(1.0));
        params.insert("cool_depth", ParamValue::Double(0.9));
        params.insert("warmth", ParamValue::Double(0.6));
        params.insert("contrast", ParamValue::Double(0.0));

        let mut src = LinearFrame::try_new(2, 1).expect("2x1");
        // Pixel 0: neutral dark shadow -> should shift cooler (B > R).
        src.set_pixel(0, 0, Rgba32F::new(0.15, 0.15, 0.15, 1.0));
        // Pixel 1: warm skin tone -> should stay warm (R > B).
        src.set_pixel(1, 0, Rgba32F::new(0.55, 0.34, 0.22, 1.0));

        let mut out = LinearFrame::try_new(2, 1).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(2, 1),
                &mut pool,
            )
            .expect("render");

        let shadow = out.get_pixel(0, 0).expect("shadow");
        let skin = out.get_pixel(1, 0).expect("skin");
        assert!(shadow.b > shadow.r + 0.04, "shadow should cool: {shadow:?}");
        assert!(skin.r > skin.b * 2.0, "skin should remain warm: {skin:?}");
    }
}
