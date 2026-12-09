//! **Bulldog Vintage Stock** — Analytical photochemical film stock & night-filter color profiles.
//!
//! Emulates classic historical photochemical color processes (Two-Strip Crimson/Cyan,
//! Three-Strip Saturated Print, Cross-Processed Reversal, and Day-for-Night Moonlight) using
//! clean-room linear color matrices and contrast curves.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, sanitize_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Vintage Stock photochemical emulation effect.
pub const VINTAGE_STOCK_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.vintage_stock";

const STOCK_PROFILES: [&str; 4] = [
    "Two-Strip Crimson/Teal",
    "Three-Strip Rich Print",
    "Cross Process Slide",
    "Day for Night Moonlight",
];

/// Analytical photochemical color process emulator.
#[derive(Debug, Default)]
pub struct VintageStockEffect;

#[inline]
fn s_curve(v: f32, strength: f32) -> f32 {
    let x = v.max(0.0);
    if strength <= 1e-5 {
        return x;
    }
    let lo = x.min(1.0);
    let curved = lo * lo * (3.0 - 2.0 * lo);
    let base = lo + (curved - lo) * strength;
    base + (x - lo)
}

impl EffectPlugin for VintageStockEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: VINTAGE_STOCK_ID.to_owned(),
            label: "Bulldog Vintage Stock".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Analytical photochemical color profiles emulating Two-Strip, Three-Strip, Cross-Process reversal, and Day-for-Night moonlight filtration."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "profile",
                    "Stock Profile",
                    "Photochemical matrix and tonal curve profile",
                    0,
                    &STOCK_PROFILES,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Print Contrast",
                    "S-curve contrast punch applied in print space",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "density",
                    "Emulsion Density",
                    "Exposure density adjustment (-1 darker print, +1 brighter print)",
                    0.0,
                    -1.5,
                    1.5,
                ),
                ParamDescriptor::double(
                    "fade",
                    "Matte Black Fade",
                    "Lifts deep blacks for vintage archival print fade",
                    0.04,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and vintage stock output (1.0)",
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
        let profile = params.get_choice("profile", 0, STOCK_PROFILES.len());
        let contrast = params.get_double("contrast", 0.45, 0.0, 1.0) as f32;
        let density = params.get_double("density", 0.0, -1.5, 1.5) as f32;
        let fade = params.get_double("fade", 0.04, 0.0, 0.25) as f32;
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

        let gain = 2.0_f32.powf(density);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }

                let r0 = clean.r.max(0.0) * gain;
                let g0 = clean.g.max(0.0) * gain;
                let b0 = clean.b.max(0.0) * gain;

                let (mut r, mut g, mut b) = match profile {
                    0 => {
                        // Two-Strip Crimson/Teal: red-orange record + cyan-green record, blue collapsed into cyan.
                        let cyan = 0.62 * g0 + 0.38 * b0;
                        let r_out = 1.08 * r0 - 0.06 * cyan;
                        let g_out = 0.06 * r0 + 0.96 * cyan;
                        let b_out = 0.02 * r0 + 0.88 * cyan;
                        (r_out.max(0.0), g_out.max(0.0), b_out.max(0.0))
                    }
                    1 => {
                        // Three-Strip Rich Dye Transfer Print: high-separation primaries & warm golden midtones.
                        let r_out = 1.18 * r0 - 0.10 * g0 - 0.04 * b0;
                        let g_out = -0.06 * r0 + 1.14 * g0 - 0.05 * b0;
                        let b_out = -0.05 * r0 - 0.08 * g0 + 1.18 * b0;
                        (r_out.max(0.0), g_out.max(0.0), b_out.max(0.0))
                    }
                    2 => {
                        // Cross Process Slide: green-yellow highlights, cyan-indigo shadows, steep red curve.
                        let luma = safe_clamp_f32(
                            (0.2126 * r0 + 0.7152 * g0 + 0.0722 * b0).sqrt(),
                            0.0,
                            1.0,
                        );
                        let r_out = s_curve(r0 * 1.12, 0.75) + 0.03 * luma;
                        let g_out = g0 * (0.94 + 0.24 * luma) + 0.02 * (1.0 - luma);
                        let b_out = b0 * (1.18 - 0.36 * luma) + 0.045 * (1.0 - luma) * (1.0 - luma);
                        (r_out.max(0.0), g_out.max(0.0), b_out.max(0.0))
                    }
                    _ => {
                        // Day for Night Moonlight: underexposed cool indigo cast, subdued reds, crisp moon highlights.
                        let y_rec = 0.2126 * r0 + 0.7152 * g0 + 0.0722 * b0;
                        let moon_r = (0.35 * r0 + 0.65 * y_rec) * 0.26;
                        let moon_g = (0.55 * g0 + 0.45 * y_rec) * 0.44;
                        let moon_b = (0.72 * b0 + 0.28 * y_rec) * 0.88;
                        (moon_r.max(0.0), moon_g.max(0.0), moon_b.max(0.0))
                    }
                };

                r = s_curve(r, contrast) * (1.0 - fade) + fade;
                g = s_curve(g, contrast) * (1.0 - fade) + fade;
                b = s_curve(b, contrast) * (1.0 - fade) + fade;

                let styled = Rgba32F::new(
                    sanitize_f32(r, 0.0).max(0.0),
                    sanitize_f32(g, 0.0).max(0.0),
                    sanitize_f32(b, 0.0).max(0.0),
                    clean.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    styled
                } else {
                    clean.lerp(styled, mix)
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

    use super::*;

    #[test]
    fn vintage_stock_transforms_all_four_profiles_and_respects_identity() {
        let effect = VintageStockEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(16, 16).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.6, 0.35, 0.2, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 16, 16),
            rod: RectD::new(0.0, 0.0, 16.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        for prof in 0..STOCK_PROFILES.len() {
            let mut active = ParamSet::defaults_from(&effect.descriptor().params);
            active.insert("profile", ParamValue::Choice(prof));
            effect
                .render(&inputs, &mut out, &active, &ctx, &mut pool)
                .unwrap();
            assert_ne!(out, src, "profile {prof} should grade image");
            if prof == 3 {
                // Day for Night shifts warm daylight into cool blue moonlight.
                let px = out.get_pixel(8, 8).unwrap();
                assert!(px.b > px.r, "Day for Night must be cool blue: {px:?}");
            }
        }
    }
}
