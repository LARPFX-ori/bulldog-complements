//! **Bulldog Frame Blend** — Temporal synthetic shutter and time-lapse motion smoother.
//!
//! Blends a symmetric or trailing window of neighboring frames `[t - r .. t + r]` in
//! linear light with configurable shutter curves (Uniform 360°, Gaussian Soft, or
//! Trailing Shutter) and optional bright-highlight preservation for night time-lapses.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus Frame Blend temporal plugin.
pub const FRAME_BLEND_ID: &str = "br.com.bulldog.complements.continuus.frame_blend";

/// Symmetric temporal window radius cap (`radius = 4` => 8 neighbors <= `MAX_TEMPORAL_FRAMES`).
const MAX_WINDOW_RADIUS: i32 = 4;

/// Temporal synthetic shutter blur and time-lapse frame blender.
#[derive(Debug, Default)]
pub struct FrameBlendEffect;

impl EffectPlugin for FrameBlendEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FRAME_BLEND_ID.to_owned(),
            label: "Bulldog Frame Blend".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Synthesizes smooth temporal shutter motion blur for time-lapses and sped-up footage by blending neighboring frames in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "window_radius",
                    "Shutter Span",
                    "Number of neighbor frames blended on each side (1 to 4)",
                    2,
                    1,
                    MAX_WINDOW_RADIUS,
                ),
                ParamDescriptor::choice(
                    "shutter_profile",
                    "Shutter Profile",
                    "Temporal weighting curve across the blended frame window",
                    0,
                    &[
                        "Uniform 360° Shutter",
                        "Gaussian Soft",
                        "Trailing Shutter",
                    ],
                ),
                ParamDescriptor::double(
                    "highlight_bias",
                    "Light Trail Boost",
                    "Preserves bright moving light streaks (e.g., night traffic trails) via max-blend bias",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the current source frame (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, frame_time: f64) -> Vec<f64> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Vec::new();
        }
        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let profile = params.get_choice("shutter_profile", 0, 3);
        let t = sanitize_f64(frame_time, 0.0);

        if profile == 2 {
            // Trailing shutter requests only past frames `[t - 2*r .. t - 1]` capped at 8.
            let past = (radius * 2).min(8);
            let mut needed = Vec::with_capacity(past as usize);
            for d in 1..=past {
                needed.push(t - f64::from(d));
            }
            needed
        } else {
            let mut needed = Vec::with_capacity((radius as usize) * 2);
            for d in -radius..=radius {
                if d != 0 {
                    needed.push(t + f64::from(d));
                }
            }
            needed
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

        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            output.resize_clear(width, height)?;
            return Ok(());
        }

        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let profile = params.get_choice("shutter_profile", 0, 3);
        let highlight_bias = params.get_double("highlight_bias", 0.0, 0.0, 1.0) as f32;
        let t = sanitize_f64(ctx.frame_time, 0.0);

        // Collect available `(frame, weight)` taps bounded to <= 9 total entries.
        let mut taps: Vec<(&LinearFrame, f32)> = Vec::with_capacity(9);
        taps.push((src, 1.0));

        if profile == 2 {
            let past = (radius * 2).min(8);
            let decay = safe_div_f32(1.8, past as f32, 0.45);
            for d in 1..=past {
                if let Some(f) = inputs.temporal_frame(t - f64::from(d), 0.45) {
                    if f.width() == width && f.height() == height {
                        let w = (-(d as f32) * decay).exp();
                        taps.push((f, w));
                    }
                }
            }
        } else {
            let sigma = (radius as f32).max(1.0) * 0.65;
            for d in -radius..=radius {
                if d == 0 {
                    continue;
                }
                if let Some(f) = inputs.temporal_frame(t + f64::from(d), 0.45) {
                    if f.width() == width && f.height() == height {
                        let w = if profile == 1 {
                            let df = d as f32;
                            (-(df * df) / (2.0 * sigma * sigma)).exp()
                        } else {
                            1.0
                        };
                        taps.push((f, w));
                    }
                }
            }
        }

        if taps.len() <= 1 {
            return output.copy_from(src);
        }

        let total_w: f32 = taps.iter().map(|(_, w)| *w).sum();
        let inv_w = safe_div_f32(1.0, total_w, 1.0);

        output.resize_clear(width, height)?;
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(start..start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                let mut acc_r = 0.0_f32;
                let mut acc_g = 0.0_f32;
                let mut acc_b = 0.0_f32;
                let mut acc_a = 0.0_f32;
                let mut max_r = 0.0_f32;
                let mut max_g = 0.0_f32;
                let mut max_b = 0.0_f32;

                for &(frame, w) in &taps {
                    let p = frame
                        .pixels()
                        .get(start + x)
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized();
                    acc_r += p.r * w;
                    acc_g += p.g * w;
                    acc_b += p.b * w;
                    acc_a += p.a * w;
                    if highlight_bias > 1e-5 {
                        max_r = max_r.max(p.r * w.min(1.0));
                        max_g = max_g.max(p.g * w.min(1.0));
                        max_b = max_b.max(p.b * w.min(1.0));
                    }
                }

                let mut br = acc_r * inv_w;
                let mut bg = acc_g * inv_w;
                let mut bb = acc_b * inv_w;
                let ba = safe_clamp_f32(acc_a * inv_w, 0.0, 1.0);

                if highlight_bias > 1e-5 {
                    br += (max_r - br).max(0.0) * highlight_bias;
                    bg += (max_g - bg).max(0.0) * highlight_bias;
                    bb += (max_b - bb).max(0.0) * highlight_bias;
                }

                let out_a = safe_clamp_f32(base.a + (ba - base.a) * mix, 0.0, 1.0);
                *dst = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(
                        base.r + (br - base.r) * mix,
                        base.g + (bg - base.g) * mix,
                        base.b + (bb - base.b) * mix,
                        out_a,
                    )
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
        TemporalFrame,
    };

    use super::*;

    #[test]
    fn frame_blend_averages_temporal_window_and_respects_identity() {
        let effect = FrameBlendEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 5.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 5.0), Some(IdentityClip::Source));
        assert!(effect.frames_needed(&id_p, 5.0).is_empty());

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("window_radius", ParamValue::Int(1));
        active.insert("shutter_profile", ParamValue::Choice(0)); // Uniform
        assert_eq!(effect.frames_needed(&active, 10.0), vec![9.0, 11.0]);

        let (w, h) = (16u32, 16u32);
        let mut pool = BufferPool::new();
        let mut f_prev = pool.acquire(w, h).unwrap();
        let mut f_cur = pool.acquire(w, h).unwrap();
        let mut f_next = pool.acquire(w, h).unwrap();
        f_prev.pixels_mut().fill(Rgba32F::new(0.9, 0.0, 0.0, 1.0));
        f_cur.pixels_mut().fill(Rgba32F::new(0.0, 0.9, 0.0, 1.0));
        f_next.pixels_mut().fill(Rgba32F::new(0.0, 0.0, 0.9, 1.0));

        let temporal = [
            TemporalFrame {
                time: 9.0,
                frame: &f_prev,
            },
            TemporalFrame {
                time: 11.0,
                frame: &f_next,
            },
        ];
        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&f_cur),
                    temporal: &temporal,
                    ..Default::default()
                },
                &mut out,
                &active,
                &ctx,
                &mut pool,
            )
            .unwrap();

        let p = out.get_pixel(8, 8).unwrap();
        assert!(
            (p.r - 0.3).abs() < 1e-4 && (p.g - 0.3).abs() < 1e-4 && (p.b - 0.3).abs() < 1e-4,
            "uniform 3-frame blend should average to (0.3, 0.3, 0.3): {p:?}"
        );
    }
}
