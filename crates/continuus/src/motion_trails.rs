//! **Bulldog Motion Trails** — Multi-frame temporal echo and motion persistence in linear light.
//!
//! Requests preceding timeline frames `[t - k .. t - 1]` via `OfxImageEffectActionGetFramesNeeded`
//! and fuses them with exponential age decay in Add, Max (Lighten), or Weighted Blend mode.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, MAX_TEMPORAL_FRAMES, ParamDescriptor, ParamSet, RenderContext, RenderInputs,
    Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus Motion Trails temporal effect.
pub const MOTION_TRAILS_ID: &str = "br.com.bulldog.complements.continuus.motion_trails";

/// Multi-frame temporal motion trails / echo processor.
#[derive(Debug, Default)]
pub struct MotionTrailsEffect;

impl EffectPlugin for MotionTrailsEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MOTION_TRAILS_ID.to_owned(),
            label: "Bulldog Motion Trails".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Multi-frame temporal motion persistence and glowing ghost trails with exponential decay and age tinting in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "trail_frames",
                    "Trail Frames",
                    "Number of previous timeline frames blended into the trail (bounded for safety)",
                    5,
                    1,
                    MAX_TEMPORAL_FRAMES as i32,
                ),
                ParamDescriptor::double(
                    "frame_step",
                    "Frame Spacing",
                    "Timeline interval in frames between consecutive trail echoes",
                    1.0,
                    0.5,
                    6.0,
                ),
                ParamDescriptor::double(
                    "decay",
                    "Trail Decay",
                    "Exponential retention factor per echo step (0.0 = off, 0.95 = long persistence)",
                    0.68,
                    0.0,
                    0.95,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Composite Mode",
                    "How trailing echoes combine with the current frame",
                    0,
                    &["Weighted Blend", "Lighten (Max)", "Add (Glow)"],
                ),
                ParamDescriptor::rgba(
                    "trail_tint",
                    "Trail Tint",
                    "Color multiplier applied progressively to older echo frames",
                    [0.92, 0.96, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between current frame (0.0) and temporal trails (1.0)",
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
        let decay = params.get_double("decay", 0.68, 0.0, 0.95);
        if mix <= 1e-6 || decay <= 1e-6 {
            return Vec::new();
        }
        let count = params.get_int("trail_frames", 5, 1, MAX_TEMPORAL_FRAMES as i32) as usize;
        let step = params.get_double("frame_step", 1.0, 0.5, 6.0);
        let t = sanitize_f64(frame_time, 0.0);
        let mut needed = Vec::with_capacity(count);
        for k in 1..=count {
            needed.push(t - (k as f64) * step);
        }
        needed
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let decay = params.get_double("decay", 0.68, 0.0, 0.95);
        if mix <= 1e-6 || decay <= 1e-6 {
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
        let count = params.get_int("trail_frames", 5, 1, MAX_TEMPORAL_FRAMES as i32) as usize;
        let step = params.get_double("frame_step", 1.0, 0.5, 6.0);
        let decay = params.get_double("decay", 0.68, 0.0, 0.95) as f32;
        let mode = params.get_choice("blend_mode", 0, 3);
        let tint = params.get_rgba("trail_tint", [0.92, 0.96, 1.0, 1.0]);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if mix <= 1e-6 || decay <= 1e-6 {
            return output.copy_from(src);
        }

        let t = sanitize_f64(ctx.frame_time, 0.0);
        let mut echoes: Vec<(&LinearFrame, f32, usize)> = Vec::with_capacity(count);
        let mut weight = decay;
        for k in 1..=count {
            let target_t = t - (k as f64) * step;
            if let Some(frame) = inputs.temporal_frame(target_t, (step * 0.45).max(0.25)) {
                echoes.push((frame, weight, k));
            }
            weight *= decay;
        }

        if echoes.is_empty() {
            return output.copy_from(src);
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                let base_pre = base.premultiply();
                let u = (x as f32 + 0.5) * inv_w;

                let result = match mode {
                    1 => {
                        // Lighten (Max): brightest echo wins per channel.
                        let mut acc = base_pre;
                        for &(frame, w, k) in &echoes {
                            let ep = if frame.width() == width && frame.height() == height {
                                frame.get_pixel_clamped(x as i32, y as i32).sanitized()
                            } else {
                                frame.sample_bilinear(u, v, true).sanitized()
                            }
                            .premultiply();
                            let age = (k as f32) / (count as f32);
                            let tr = 1.0 + (tint[0] - 1.0) * age;
                            let tg = 1.0 + (tint[1] - 1.0) * age;
                            let tb = 1.0 + (tint[2] - 1.0) * age;
                            acc.r = acc.r.max(ep.r * w * tr);
                            acc.g = acc.g.max(ep.g * w * tg);
                            acc.b = acc.b.max(ep.b * w * tb);
                            acc.a = acc.a.max(ep.a * w);
                        }
                        acc.unpremultiply()
                    }
                    2 => {
                        // Additive linear glow trail.
                        let mut acc = base_pre;
                        for &(frame, w, k) in &echoes {
                            let ep = if frame.width() == width && frame.height() == height {
                                frame.get_pixel_clamped(x as i32, y as i32).sanitized()
                            } else {
                                frame.sample_bilinear(u, v, true).sanitized()
                            }
                            .premultiply();
                            let age = (k as f32) / (count as f32);
                            let tr = 1.0 + (tint[0] - 1.0) * age;
                            let tg = 1.0 + (tint[1] - 1.0) * age;
                            let tb = 1.0 + (tint[2] - 1.0) * age;
                            acc.r += ep.r * w * tr * 0.65;
                            acc.g += ep.g * w * tg * 0.65;
                            acc.b += ep.b * w * tb * 0.65;
                            acc.a = safe_clamp_f32(acc.a.max(ep.a * w), 0.0, 1.0);
                        }
                        acc.unpremultiply()
                    }
                    _ => {
                        // Energy-conserving exponentially weighted temporal blend.
                        let mut acc_r = base_pre.r;
                        let mut acc_g = base_pre.g;
                        let mut acc_b = base_pre.b;
                        let mut acc_a = base_pre.a;
                        let mut sum_w = 1.0_f32;
                        for &(frame, w, k) in &echoes {
                            let ep = if frame.width() == width && frame.height() == height {
                                frame.get_pixel_clamped(x as i32, y as i32).sanitized()
                            } else {
                                frame.sample_bilinear(u, v, true).sanitized()
                            }
                            .premultiply();
                            let age = (k as f32) / (count as f32);
                            let tr = 1.0 + (tint[0] - 1.0) * age;
                            let tg = 1.0 + (tint[1] - 1.0) * age;
                            let tb = 1.0 + (tint[2] - 1.0) * age;
                            acc_r += ep.r * w * tr;
                            acc_g += ep.g * w * tg;
                            acc_b += ep.b * w * tb;
                            acc_a += ep.a * w;
                            sum_w += w;
                        }
                        let inv_s = safe_div_f32(1.0, sum_w, 1.0);
                        Rgba32F::new(
                            acc_r * inv_s,
                            acc_g * inv_s,
                            acc_b * inv_s,
                            safe_clamp_f32(acc_a * inv_s, 0.0, 1.0),
                        )
                        .unpremultiply()
                    }
                };

                *dst = if mix >= 1.0 - 1e-6 {
                    result
                } else {
                    base.lerp(result, mix)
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
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32, t: f64) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: t,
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
    fn motion_trails_persists_moving_dot_across_previous_frames() {
        let effect = MotionTrailsEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());
        assert!(effect.uses_temporal_access());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("trail_frames", ParamValue::Int(2));
        assert_eq!(effect.frames_needed(&params, 10.0), vec![9.0, 8.0]);

        let mut f8 = LinearFrame::try_new(16, 16).expect("f8");
        let mut f9 = LinearFrame::try_new(16, 16).expect("f9");
        let mut f10 = LinearFrame::try_new(16, 16).expect("f10");
        for f in [&mut f8, &mut f9, &mut f10] {
            for px in f.pixels_mut() {
                *px = Rgba32F::BLACK;
            }
        }
        f8.set_pixel(4, 8, Rgba32F::WHITE);
        f9.set_pixel(8, 8, Rgba32F::WHITE);
        f10.set_pixel(12, 8, Rgba32F::WHITE);

        let temporal = [
            TemporalFrame {
                time: 8.0,
                frame: &f8,
            },
            TemporalFrame {
                time: 9.0,
                frame: &f9,
            },
        ];
        let inputs = RenderInputs {
            source: Some(&f10),
            temporal: &temporal,
            ..Default::default()
        };
        params.insert("blend_mode", ParamValue::Choice(1)); // Lighten
        let mut out = LinearFrame::try_new(16, 16).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &inputs,
                &mut out,
                &params,
                &test_ctx(16, 16, 10.0),
                &mut pool,
            )
            .expect("render");

        let p_curr = out.get_pixel(12, 8).expect("curr").r;
        let p_prev1 = out.get_pixel(8, 8).expect("prev1").r;
        let p_prev2 = out.get_pixel(4, 8).expect("prev2").r;
        assert!(p_curr > p_prev1 && p_prev1 > p_prev2 && p_prev2 > 0.2);
    }
}
