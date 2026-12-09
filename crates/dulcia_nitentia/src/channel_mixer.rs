//! **Bulldog Channel Mixer** — Linear 3×3 RGB matrix mixer, weighted monochrome, and channel swap.
//!
//! Remaps output Red, Green, and Blue channels as arbitrary linear combinations of input R/G/B,
//! supports weighted black-and-white film filter emulation, and optional channel inversion.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, sanitize_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Channel Mixer utility.
pub const CHANNEL_MIXER_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.channel_mixer";

/// Linear 3×3 RGB channel matrix mixer with monochrome mode and channel inversion.
#[derive(Debug, Default)]
pub struct ChannelMixerEffect;

impl EffectPlugin for ChannelMixerEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CHANNEL_MIXER_ID.to_owned(),
            label: "Bulldog Channel Mixer".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Linear 3x3 RGB channel matrix mixer with weighted monochrome conversion and channel inversion."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double("r_from_r", "Red <- Red", "Input Red weight in output Red", 1.0, -2.0, 2.0),
                ParamDescriptor::double("r_from_g", "Red <- Green", "Input Green weight in output Red", 0.0, -2.0, 2.0),
                ParamDescriptor::double("r_from_b", "Red <- Blue", "Input Blue weight in output Red", 0.0, -2.0, 2.0),
                ParamDescriptor::double("g_from_r", "Green <- Red", "Input Red weight in output Green", 0.0, -2.0, 2.0),
                ParamDescriptor::double("g_from_g", "Green <- Green", "Input Green weight in output Green", 1.0, -2.0, 2.0),
                ParamDescriptor::double("g_from_b", "Green <- Blue", "Input Blue weight in output Green", 0.0, -2.0, 2.0),
                ParamDescriptor::double("b_from_r", "Blue <- Red", "Input Red weight in output Blue", 0.0, -2.0, 2.0),
                ParamDescriptor::double("b_from_g", "Blue <- Green", "Input Green weight in output Blue", 0.0, -2.0, 2.0),
                ParamDescriptor::double("b_from_b", "Blue <- Blue", "Input Blue weight in output Blue", 1.0, -2.0, 2.0),
                ParamDescriptor::boolean(
                    "monochrome",
                    "Monochrome (Use Red Row)",
                    "Outputs grayscale monochrome computed from the Red row weights",
                    false,
                ),
                ParamDescriptor::boolean(
                    "invert_rgb",
                    "Invert Output RGB",
                    "Inverts mixed RGB channels around 1.0 (negative film effect)",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and mixed output (1.0)",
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
        let mono = params.get_bool("monochrome", false);
        let inv = params.get_bool("invert_rgb", false);
        if mono || inv {
            return None;
        }
        let rr = params.get_double("r_from_r", 1.0, -2.0, 2.0);
        let rg = params.get_double("r_from_g", 0.0, -2.0, 2.0);
        let rb = params.get_double("r_from_b", 0.0, -2.0, 2.0);
        let gr = params.get_double("g_from_r", 0.0, -2.0, 2.0);
        let gg = params.get_double("g_from_g", 1.0, -2.0, 2.0);
        let gb = params.get_double("g_from_b", 0.0, -2.0, 2.0);
        let br = params.get_double("b_from_r", 0.0, -2.0, 2.0);
        let bg = params.get_double("b_from_g", 0.0, -2.0, 2.0);
        let bb = params.get_double("b_from_b", 1.0, -2.0, 2.0);
        if (rr - 1.0).abs() <= 1e-6
            && rg.abs() <= 1e-6
            && rb.abs() <= 1e-6
            && gr.abs() <= 1e-6
            && (gg - 1.0).abs() <= 1e-6
            && gb.abs() <= 1e-6
            && br.abs() <= 1e-6
            && bg.abs() <= 1e-6
            && (bb - 1.0).abs() <= 1e-6
        {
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
        let rr = params.get_double("r_from_r", 1.0, -2.0, 2.0) as f32;
        let rg = params.get_double("r_from_g", 0.0, -2.0, 2.0) as f32;
        let rb = params.get_double("r_from_b", 0.0, -2.0, 2.0) as f32;
        let gr = params.get_double("g_from_r", 0.0, -2.0, 2.0) as f32;
        let gg = params.get_double("g_from_g", 1.0, -2.0, 2.0) as f32;
        let gb = params.get_double("g_from_b", 0.0, -2.0, 2.0) as f32;
        let br = params.get_double("b_from_r", 0.0, -2.0, 2.0) as f32;
        let bg = params.get_double("b_from_g", 0.0, -2.0, 2.0) as f32;
        let bb = params.get_double("b_from_b", 1.0, -2.0, 2.0) as f32;
        let mono = params.get_bool("monochrome", false);
        let invert = params.get_bool("invert_rgb", false);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if self.is_identity(params, ctx.frame_time).is_some() {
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

                let (mut r, mut g, mut b) = if mono {
                    let m = (rr * clean.r + rg * clean.g + rb * clean.b).max(0.0);
                    (m, m, m)
                } else {
                    (
                        (rr * clean.r + rg * clean.g + rb * clean.b).max(0.0),
                        (gr * clean.r + gg * clean.g + gb * clean.b).max(0.0),
                        (br * clean.r + bg * clean.g + bb * clean.b).max(0.0),
                    )
                };

                if invert {
                    r = (1.0 - r).max(0.0);
                    g = (1.0 - g).max(0.0);
                    b = (1.0 - b).max(0.0);
                }

                let mixed = Rgba32F::new(
                    sanitize_f32(r, 0.0).max(0.0),
                    sanitize_f32(g, 0.0).max(0.0),
                    sanitize_f32(b, 0.0).max(0.0),
                    clean.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    mixed
                } else {
                    clean.lerp(mixed, mix)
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
    fn channel_mixer_swaps_channels_supports_monochrome_and_identity() {
        let effect = ChannelMixerEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(8, 8).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.2, 0.1, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 8, 8),
            rod: RectD::new(0.0, 0.0, 8.0, 8.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        // Swap Red <-> Blue.
        p.insert("r_from_r", ParamValue::Double(0.0));
        p.insert("r_from_b", ParamValue::Double(1.0));
        p.insert("b_from_b", ParamValue::Double(0.0));
        p.insert("b_from_r", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), None);
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        let swapped = out.get_pixel(4, 4).unwrap();
        assert!((swapped.r - 0.1).abs() < 1e-5 && (swapped.b - 0.8).abs() < 1e-5);

        // Monochrome mode outputs equal R=G=B.
        let mut mono_p = ParamSet::defaults_from(&effect.descriptor().params);
        mono_p.insert("r_from_r", ParamValue::Double(0.5));
        mono_p.insert("r_from_g", ParamValue::Double(0.5));
        mono_p.insert("monochrome", ParamValue::Bool(true));
        effect
            .render(&inputs, &mut out, &mono_p, &ctx, &mut pool)
            .unwrap();
        let m = out.get_pixel(4, 4).unwrap();
        assert!((m.r - 0.5).abs() < 1e-5 && (m.r - m.g).abs() < 1e-6 && (m.g - m.b).abs() < 1e-6);
    }
}
