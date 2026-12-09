//! **Bulldog Frame Posterize** — Stop-motion frame-rate quantization & temporal jitter.
//!
//! Quantizes timeline frame selection to fixed intervals (`step` frames) with optional
//! deterministic frame-index jitter for stylized animation and shutter-step cadence.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, frame_time_to_key,
    hash_2d_signed, render_rows_parallel, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus Frame Posterize effect.
pub const FRAME_POSTERIZE_ID: &str = "br.com.bulldog.complements.continuus.frame_posterize";

/// Temporal frame-step quantization and deterministic jitter effect.
#[derive(Debug, Default)]
pub struct FramePosterizeEffect;

impl FramePosterizeEffect {
    fn compute_target_time(params: &ParamSet, frame_time: f64) -> f64 {
        let t = sanitize_f64(frame_time, 0.0);
        let step = params.get_int("frame_step", 3, 1, 24) as f64;
        let phase = params.get_int("phase_offset", 0, 0, 23) as f64;
        let jitter_range = params.get_int("jitter_frames", 0, 0, 4);
        let seed = params.get_int("seed", 17, 0, 999_999) as u64;

        let mut target = if step <= 1.0 {
            t
        } else {
            ((t - phase) / step).floor() * step + phase
        };

        if jitter_range > 0 {
            let bucket_key = frame_time_to_key(target);
            let h = hash_2d_signed(0, 0, bucket_key, seed);
            let j_off = (f64::from(h) * f64::from(jitter_range)).round();
            target += j_off;
        }
        target
    }
}

impl EffectPlugin for FramePosterizeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FRAME_POSTERIZE_ID.to_owned(),
            label: "Bulldog Frame Posterize".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Quantizes timeline cadence into stop-motion frame steps with optional deterministic frame jitter."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "frame_step",
                    "Frame Step",
                    "Holds each frame for N frames (1 = original cadence, 2 = half rate, 3 = thirds)",
                    3,
                    1,
                    24,
                ),
                ParamDescriptor::int(
                    "phase_offset",
                    "Phase Offset",
                    "Shifts the frame-hold cadence boundary in frames",
                    0,
                    0,
                    23,
                ),
                ParamDescriptor::int(
                    "jitter_frames",
                    "Temporal Jitter",
                    "Optional deterministic random frame offset in +/- frames",
                    0,
                    0,
                    4,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for temporal jitter",
                    17,
                    0,
                    999_999,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and quantized frame (1.0)",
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
        let t = sanitize_f64(frame_time, 0.0);
        let target = Self::compute_target_time(params, t);
        if (target - t).abs() <= 1e-6 {
            Vec::new()
        } else {
            vec![target]
        }
    }

    fn is_identity(&self, params: &ParamSet, frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let t = sanitize_f64(frame_time, 0.0);
        let target = Self::compute_target_time(params, t);
        if (target - t).abs() <= 1e-6 {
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

        let t = sanitize_f64(ctx.frame_time, 0.0);
        let target = Self::compute_target_time(params, t);
        let Some(held) = inputs.temporal_frame(target, 0.45) else {
            return output.copy_from(src);
        };

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if mix >= 1.0 - 1e-6 && held.width() == width && held.height() == height {
            return output.copy_from(held);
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
                let u = (x as f32 + 0.5) * inv_w;
                let hp = if held.width() == width && held.height() == height {
                    held.get_pixel_clamped(x as i32, y as i32).sanitized()
                } else {
                    held.sample_bilinear(u, v, true).sanitized()
                };
                *dst = base.lerp(hp, mix);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI, Rgba32F,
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
    fn frame_posterize_quantizes_and_substitutes_held_frame() {
        let effect = FramePosterizeEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());
        assert!(effect.uses_temporal_access());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("frame_step", ParamValue::Int(4));
        assert_eq!(effect.is_identity(&params, 8.0), Some(IdentityClip::Source));
        assert_eq!(effect.frames_needed(&params, 10.0), vec![8.0]);

        let mut f8 = LinearFrame::try_new(8, 8).expect("f8");
        let mut f10 = LinearFrame::try_new(8, 8).expect("f10");
        for px in f8.pixels_mut() {
            *px = Rgba32F::new(0.2, 0.7, 0.4, 1.0);
        }
        for px in f10.pixels_mut() {
            *px = Rgba32F::new(0.9, 0.1, 0.1, 1.0);
        }

        let temporal = [TemporalFrame {
            time: 8.0,
            frame: &f8,
        }];
        let inputs = RenderInputs {
            source: Some(&f10),
            temporal: &temporal,
            ..Default::default()
        };
        let mut out = LinearFrame::try_new(8, 8).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(&inputs, &mut out, &params, &test_ctx(8, 8, 10.0), &mut pool)
            .expect("render");

        assert_eq!(out.pixels(), f8.pixels());
    }
}
