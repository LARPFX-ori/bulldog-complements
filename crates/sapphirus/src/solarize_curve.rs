//! **Bulldog Solarize Curve** — Sabattier partial tonal inversion and spectral false-color remapping.
//!
//! Folds signal tones above a configurable luminance threshold back down smoothly (darkroom
//! Sabattier solarization) or maps tones through continuous cosine spectral false-color palettes.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Solarize Curve stylization effect.
pub const SOLARIZE_CURVE_ID: &str = "br.com.bulldog.complements.sapphirus.solarize_curve";

const SOLARIZE_MODES: [&str; 4] = [
    "Classic Sabattier",
    "Inverted Sabattier",
    "Thermal Spectrum",
    "Iridescent Cycle",
];

/// Sabattier partial tonal inversion and spectral false-color stylizer.
#[derive(Debug, Default)]
pub struct SolarizeCurveEffect;

#[inline]
fn fold_channel(v: f32, threshold: f32, inverted: bool) -> f32 {
    let s = safe_clamp_f32(v.max(0.0).sqrt(), 0.0, 1.0);
    let folded = if s <= threshold {
        safe_div_f32(s, threshold.max(0.05), s)
    } else {
        let span = (1.0 - threshold).max(0.05);
        1.0 - safe_clamp_f32((s - threshold) / span, 0.0, 1.0)
    };
    let out_s = if inverted { 1.0 - folded } else { folded };
    out_s * out_s
}

#[inline]
fn cosine_palette(t: f32, thermal: bool) -> (f32, f32, f32) {
    let tc = safe_clamp_f32(t, 0.0, 1.0);
    if thermal {
        // Deep indigo -> magenta -> fiery orange -> bright yellow-white.
        let r = safe_clamp_f32(0.08 + 1.15 * (tc * 1.15).powf(1.2), 0.0, 1.0);
        let g = safe_clamp_f32(((tc - 0.35) * 1.55).max(0.0).powf(1.3), 0.0, 1.0);
        let b = safe_clamp_f32(
            (0.65 * (tc * core::f32::consts::PI).sin()).max(0.0) + ((tc - 0.78) * 4.2).max(0.0),
            0.0,
            1.0,
        );
        (r * r, g * g, b * b)
    } else {
        let r = 0.5 + 0.5 * (TAU * (tc + 0.00)).cos();
        let g = 0.5 + 0.5 * (TAU * (tc + 0.33)).cos();
        let b = 0.5 + 0.5 * (TAU * (tc + 0.67)).cos();
        (r * r, g * g, b * b)
    }
}

impl EffectPlugin for SolarizeCurveEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SOLARIZE_CURVE_ID.to_owned(),
            label: "Bulldog Solarize Curve".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Darkroom Sabattier partial tonal inversion above a configurable threshold with optional thermal and iridescent spectral remapping."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Curve Mode",
                    "Sabattier inversion profile or spectral false-color palette",
                    0,
                    &SOLARIZE_MODES,
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Inversion Threshold",
                    "Perceptual tonal midpoint above which tones fold back down",
                    0.50,
                    0.08,
                    0.92,
                ),
                ParamDescriptor::double(
                    "phase",
                    "Spectral Phase",
                    "Color cycle phase offset for spectral false-color modes",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "cycles",
                    "Spectral Cycles",
                    "Number of iridescent spectrum cycles across luminance range",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and solarized output (1.0)",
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
        let mode = params.get_choice("mode", 0, SOLARIZE_MODES.len());
        let threshold = params.get_double("threshold", 0.50, 0.08, 0.92) as f32;
        let phase = params.get_double("phase", 0.0, -1.0, 1.0) as f32;
        let cycles = params.get_double("cycles", 1.0, 0.25, 4.0) as f32;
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

                let (r, g, b) = match mode {
                    1 => (
                        fold_channel(clean.r, threshold, true),
                        fold_channel(clean.g, threshold, true),
                        fold_channel(clean.b, threshold, true),
                    ),
                    2 => {
                        let y_p = safe_clamp_f32(clean.luma_rec709().max(0.0).sqrt(), 0.0, 1.0);
                        let t = safe_clamp_f32(
                            (y_p - (threshold - 0.5) * 0.5) + phase * 0.25,
                            0.0,
                            1.0,
                        );
                        cosine_palette(t, true)
                    }
                    3 => {
                        let y_p = safe_clamp_f32(clean.luma_rec709().max(0.0).sqrt(), 0.0, 1.0);
                        let t = (y_p * cycles + phase).rem_euclid(1.0);
                        cosine_palette(t, false)
                    }
                    _ => (
                        fold_channel(clean.r, threshold, false),
                        fold_channel(clean.g, threshold, false),
                        fold_channel(clean.b, threshold, false),
                    ),
                };

                let styled = Rgba32F::new(r, g, b, clean.a);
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
    fn solarize_curve_folds_highlights_above_threshold_and_respects_identity() {
        let effect = SolarizeCurveEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(3, 1).unwrap();
        // Perceptual luma: 0.0 -> 0.0, 0.25 -> 0.5 (peak), 1.0 -> 1.0 (folded back to 0.0).
        src.set_pixel(0, 0, Rgba32F::new(0.0, 0.0, 0.0, 1.0));
        src.set_pixel(1, 0, Rgba32F::new(0.25, 0.25, 0.25, 1.0));
        src.set_pixel(2, 0, Rgba32F::new(1.0, 1.0, 1.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 3, 1),
            rod: RectD::new(0.0, 0.0, 3.0, 1.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();
        let active = ParamSet::defaults_from(&effect.descriptor().params);
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        assert!(out.get_pixel(1, 0).unwrap().r > 0.95);
        assert!(out.get_pixel(2, 0).unwrap().r < 0.02);
    }
}
