//! **Bulldog Anamorphic Streak** — Linear-light horizontal anamorphic lens flare streaks.
//!
//! Extracts bright highlights above threshold and propagates them symmetrically across
//! each scanline via bidirectional exponential IIR filtering for true cinema anamorphic
//! streaks with spectral tinting and RoD/RoI expansion.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Sapphirus Anamorphic Streak optical flare effect.
pub const ANAMORPHIC_STREAK_ID: &str = "br.com.bulldog.complements.sapphirus.anamorphic_streak";

const DEFAULT_STREAK_COLOR: [f64; 4] = [0.22, 0.56, 1.0, 1.0];

/// Bidirectional exponential anamorphic horizontal flare streak filter.
#[derive(Debug, Default)]
pub struct AnamorphicStreakEffect;

impl AnamorphicStreakEffect {
    fn streak_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 1.1, 0.0, 4.0);
        let length = params.get_double("length", 0.28, 0.0, 1.0);
        if intensity <= 1e-6 || length <= 1e-6 {
            return 0.0;
        }
        (length * rect.width().max(1.0) * 0.5).min(512.0)
    }
}

impl EffectPlugin for AnamorphicStreakEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ANAMORPHIC_STREAK_ID.to_owned(),
            label: "Bulldog Anamorphic Streak".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Cinema anamorphic horizontal lens flare streaks extracted from HDR highlights with bidirectional exponential decay and spectral tinting."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Highlight Threshold",
                    "Minimum linear luminance that emits anamorphic horizontal streaks",
                    0.72,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Streak Intensity",
                    "Master emission strength of the anamorphic streaks (0.0 = off)",
                    1.1,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "length",
                    "Streak Length",
                    "Horizontal optical decay length normalized to frame width",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "vertical_softness",
                    "Vertical Softness",
                    "Subtle vertical bloom thickness of the streak band",
                    0.004,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::rgba(
                    "streak_color",
                    "Streak Tint",
                    "Linear color tint of the anamorphic flare coating (classic cobalt blue default)",
                    DEFAULT_STREAK_COLOR,
                ),
                ParamDescriptor::double(
                    "source_chroma",
                    "Preserve Source Color",
                    "Mixes original highlight hue into the tinted streak",
                    0.35,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.1, 0.0, 4.0);
        let length = params.get_double("length", 0.28, 0.0, 1.0);
        if intensity <= 1e-6 || length <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad_x = Self::streak_padding(src_rod, params);
        src_rod.expand(pad_x, 0.0)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad_x = Self::streak_padding(render_window, params);
        render_window.expand(pad_x, 0.0)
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
        let threshold = params.get_double("threshold", 0.72, 0.0, 4.0) as f32;
        let intensity = params.get_double("intensity", 1.1, 0.0, 4.0) as f32;
        let length = params.get_double("length", 0.28, 0.0, 1.0) as f32;
        let v_soft = params.get_double("vertical_softness", 0.004, 0.0, 0.04);
        let [sr, sg, sb, _] = params.get_rgba("streak_color", DEFAULT_STREAK_COLOR);
        let source_chroma = params.get_double("source_chroma", 0.35, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if intensity <= 1e-6 || length <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        // Exponential decay per pixel: sigma_px scales linearly with frame width (resolution independent).
        let decay_px = (length * (width as f32) * 0.22).max(1.0);
        let alpha_iir = (-1.0 / decay_px).exp();
        let norm_gain = (1.0 - alpha_iir) * 0.5;

        let mut streak = pool.acquire(width, height)?;
        let streak_res = render_rows_parallel(&mut streak, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            // Causal left-to-right exponential pass.
            let (mut fr, mut fg, mut fb) = (0.0_f32, 0.0_f32, 0.0_f32);
            for (s, dst) in s_row.iter().zip(out_row.iter_mut()) {
                let clean = s.sanitized();
                let luma = clean.luma_rec709().max(0.0);
                let excess = (luma - threshold).max(0.0) * clean.a;
                let (er, eg, eb) = if excess > 0.0 && luma > 1e-6 {
                    let ratio = excess / luma;
                    let cr = clean.r.max(0.0) * ratio;
                    let cg = clean.g.max(0.0) * ratio;
                    let cb = clean.b.max(0.0) * ratio;
                    (
                        excess * (1.0 - source_chroma) + cr * source_chroma,
                        excess * (1.0 - source_chroma) + cg * source_chroma,
                        excess * (1.0 - source_chroma) + cb * source_chroma,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                fr = fr * alpha_iir + er;
                fg = fg * alpha_iir + eg;
                fb = fb * alpha_iir + eb;
                *dst = Rgba32F::new(fr, fg, fb, 1.0);
            }

            // Anti-causal right-to-left exponential pass summed symmetrically.
            let (mut br, mut bg, mut bb) = (0.0_f32, 0.0_f32, 0.0_f32);
            for (s, dst) in s_row.iter().rev().zip(out_row.iter_mut().rev()) {
                let clean = s.sanitized();
                let luma = clean.luma_rec709().max(0.0);
                let excess = (luma - threshold).max(0.0) * clean.a;
                let (er, eg, eb) = if excess > 0.0 && luma > 1e-6 {
                    let ratio = excess / luma;
                    let cr = clean.r.max(0.0) * ratio;
                    let cg = clean.g.max(0.0) * ratio;
                    let cb = clean.b.max(0.0) * ratio;
                    (
                        excess * (1.0 - source_chroma) + cr * source_chroma,
                        excess * (1.0 - source_chroma) + cg * source_chroma,
                        excess * (1.0 - source_chroma) + cb * source_chroma,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                br = br * alpha_iir + er;
                bg = bg * alpha_iir + eg;
                bb = bb * alpha_iir + eb;
                dst.r = (dst.r + br) * norm_gain * sr.max(0.0);
                dst.g = (dst.g + bg) * norm_gain * sg.max(0.0);
                dst.b = (dst.b + bb) * norm_gain * sb.max(0.0);
                dst.a = 1.0;
            }
        });
        if let Err(err) = streak_res {
            pool.release(streak);
            return Err(err);
        }

        // Optional slight Gaussian softening for realistic lens coating spread.
        let soft_px =
            normalized_radius_to_pixels(v_soft, width, height, MAX_BLUR_RADIUS_PX).min(24);
        let final_streak = if soft_px > 0 {
            let mut soft_buf = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let blur_res =
                gaussian_approx_blur(&streak, &mut soft_buf, &mut scratch, soft_px, ctx.abort);
            pool.release(streak);
            pool.release(scratch);
            if let Err(err) = blur_res {
                pool.release(soft_buf);
                return Err(err);
            }
            soft_buf
        } else {
            streak
        };

        let st_pixels = final_streak.pixels();
        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(f_row)) =
                (src_pixels.get(range.clone()), st_pixels.get(range))
            {
                for ((s, f), o) in s_row.iter().zip(f_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    let add_r = sanitize_f32(f.r.max(0.0) * intensity * 3.5, 0.0);
                    let add_g = sanitize_f32(f.g.max(0.0) * intensity * 3.5, 0.0);
                    let add_b = sanitize_f32(f.b.max(0.0) * intensity * 3.5, 0.0);

                    let pre_r = clean.r.max(0.0) * clean.a + add_r;
                    let pre_g = clean.g.max(0.0) * clean.a + add_g;
                    let pre_b = clean.b.max(0.0) * clean.a + add_b;
                    let emit_a = safe_clamp_f32(add_r.max(add_g).max(add_b), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                    if out_a <= 1e-6 {
                        *o = Rgba32F::TRANSPARENT;
                    } else {
                        let inv_a = safe_div_f32(1.0, out_a, 0.0);
                        *o = Rgba32F::new(pre_r * inv_a, pre_g * inv_a, pre_b * inv_a, out_a);
                    }
                }
            }
        });
        pool.release(final_streak);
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
    fn anamorphic_streak_projects_horizontal_blue_flare_and_respects_identity() {
        let effect = AnamorphicStreakEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &p, 0.0);
        assert!(rod.x1 < 0.0 && rod.x2 > 100.0);

        p.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 24).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);
        src.set_pixel(24, 12, Rgba32F::new(4.0, 4.0, 4.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 24),
            rod: RectD::new(0.0, 0.0, 48.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("vertical_softness", ParamValue::Double(0.0));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Horizontal pixels on row 12 receive strong cobalt-blue streak; row 2 stays dark.
        let horiz = out.get_pixel(30, 12).unwrap();
        let off_row = out.get_pixel(24, 2).unwrap();
        assert!(horiz.b > 0.05 && horiz.b > horiz.r, "{horiz:?}");
        assert!(off_row.b < 1e-5, "{off_row:?}");
    }
}
