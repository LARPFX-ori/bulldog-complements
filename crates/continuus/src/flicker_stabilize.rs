//! **Bulldog Flicker Stabilize** — Multi-frame exposure and color-flicker normalizer.
//!
//! Computes global luminance (or per-channel RGB) averages across a symmetric temporal
//! window `[t - r .. t + r]` and normalizes per-frame gain smoothly without smearing motion.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus Flicker Stabilize effect.
pub const FLICKER_STABILIZE_ID: &str = "br.com.bulldog.complements.continuus.flicker_stabilize";

/// Symmetric temporal window radius cap (radius 4 => 8 neighbors <= `MAX_TEMPORAL_FRAMES`).
const MAX_WINDOW_RADIUS: i32 = 4;

/// Temporal exposure/lighting flicker stabilizer.
#[derive(Debug, Default)]
pub struct FlickerStabilizeEffect;

/// Computes subsampled average linear `(r, g, b, luma)` over a frame in O(1) bounded samples.
fn measure_frame_means(frame: &LinearFrame) -> (f32, f32, f32, f32) {
    let w = frame.width();
    let h = frame.height();
    if w == 0 || h == 0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let step_x = (w / 64).max(1);
    let step_y = (h / 64).max(1);

    let mut sum_r = 0.0_f64;
    let mut sum_g = 0.0_f64;
    let mut sum_b = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut count = 0u64;

    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let p = frame.get_pixel_clamped(x as i32, y as i32).sanitized();
            if p.a > 1e-4 {
                let r = f64::from(p.r.max(0.0));
                let g = f64::from(p.g.max(0.0));
                let b = f64::from(p.b.max(0.0));
                sum_r += r;
                sum_g += g;
                sum_b += b;
                sum_y += 0.2126 * r + 0.7152 * g + 0.0722 * b;
                count = count.saturating_add(1);
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    if count == 0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let inv = 1.0 / (count as f64);
    (
        (sum_r * inv) as f32,
        (sum_g * inv) as f32,
        (sum_b * inv) as f32,
        (sum_y * inv) as f32,
    )
}

impl EffectPlugin for FlickerStabilizeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FLICKER_STABILIZE_ID.to_owned(),
            label: "Bulldog Flicker Stabilize".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Removes lighting, timelapse, and LED exposure flicker by normalizing frame luminance or RGB gain against a symmetric temporal window."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "window_radius",
                    "Temporal Radius",
                    "Neighbor frames analyzed on each side of the current frame (1 to 4)",
                    2,
                    1,
                    MAX_WINDOW_RADIUS,
                ),
                ParamDescriptor::double(
                    "strength",
                    "Stabilize Strength",
                    "Amount of exposure flicker correction applied (0.0 = off, 1.0 = full match)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "max_gain_stops",
                    "Max Gain Limit (Stops)",
                    "Safety clamp preventing extreme brightness swings across hard scene cuts",
                    1.0,
                    0.1,
                    3.0,
                ),
                ParamDescriptor::choice(
                    "channel_mode",
                    "Correction Mode",
                    "Stabilize overall exposure luminance or balance RGB channels independently",
                    0,
                    &["Luminance (Exposure)", "Per-Channel RGB"],
                ),
            ],
        }
    }

    fn uses_temporal_access(&self) -> bool {
        true
    }

    fn frames_needed(&self, params: &ParamSet, frame_time: f64) -> Vec<f64> {
        let strength = params.get_double("strength", 1.0, 0.0, 1.0);
        if strength <= 1e-6 {
            return Vec::new();
        }
        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let t = sanitize_f64(frame_time, 0.0);
        let mut needed = Vec::with_capacity((radius as usize) * 2);
        for d in -radius..=radius {
            if d != 0 {
                needed.push(t + f64::from(d));
            }
        }
        needed
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let strength = params.get_double("strength", 1.0, 0.0, 1.0);
        if strength <= 1e-6 {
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
        let strength = params.get_double("strength", 1.0, 0.0, 1.0) as f32;
        if strength <= 1e-6 {
            return output.copy_from(src);
        }

        let radius = params.get_int("window_radius", 2, 1, MAX_WINDOW_RADIUS);
        let max_stops = params.get_double("max_gain_stops", 1.0, 0.1, 3.0) as f32;
        let channel_mode = params.get_choice("channel_mode", 0, 2);
        let t = sanitize_f64(ctx.frame_time, 0.0);

        let (cur_r, cur_g, cur_b, cur_y) = measure_frame_means(src);
        if cur_y <= 1e-5 {
            return output.copy_from(src);
        }

        // Gaussian-like temporal weights across available neighbors + current frame.
        let mut acc_r = cur_r;
        let mut acc_g = cur_g;
        let mut acc_b = cur_b;
        let mut acc_y = cur_y;
        let mut acc_w = 1.0_f32;
        let mut found_neighbors = 0usize;

        let sigma = (radius as f32).max(1.0) * 0.75;
        for d in -radius..=radius {
            if d == 0 {
                continue;
            }
            if let Some(nb) = inputs.temporal_frame(t + f64::from(d), 0.45) {
                let (nr, ng, nb_c, ny) = measure_frame_means(nb);
                if ny > 1e-5 {
                    let df = d as f32;
                    let w = (-(df * df) / (2.0 * sigma * sigma)).exp();
                    acc_r += nr * w;
                    acc_g += ng * w;
                    acc_b += nb_c * w;
                    acc_y += ny * w;
                    acc_w += w;
                    found_neighbors += 1;
                }
            }
        }

        if found_neighbors == 0 {
            return output.copy_from(src);
        }

        let inv_w = safe_div_f32(1.0, acc_w, 1.0);
        let target_r = acc_r * inv_w;
        let target_g = acc_g * inv_w;
        let target_b = acc_b * inv_w;
        let target_y = acc_y * inv_w;

        let max_mul = 2.0_f32.powf(max_stops);
        let min_mul = safe_div_f32(1.0, max_mul, 0.25);

        let clamp_gain = |num: f32, den: f32| -> f32 {
            let raw = safe_clamp_f32(safe_div_f32(num, den.max(1e-5), 1.0), min_mul, max_mul);
            1.0 + (raw - 1.0) * strength
        };

        let (gain_r, gain_g, gain_b) = if channel_mode == 1 {
            (
                clamp_gain(target_r, cur_r),
                clamp_gain(target_g, cur_g),
                clamp_gain(target_b, cur_b),
            )
        } else {
            let gy = clamp_gain(target_y, cur_y);
            (gy, gy, gy)
        };

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_px.get(start..start + w_usize) {
                for (sp, dst) in s_row.iter().zip(out_row.iter_mut()) {
                    let p = sp.sanitized();
                    if p.a <= 1e-6 {
                        *dst = Rgba32F::TRANSPARENT;
                    } else {
                        *dst = Rgba32F::new(
                            (p.r * gain_r).max(0.0),
                            (p.g * gain_g).max(0.0),
                            (p.b * gain_b).max(0.0),
                            p.a,
                        );
                    }
                }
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
    fn flicker_stabilize_pulls_dark_flicker_frame_back_toward_neighbors() {
        let effect = FlickerStabilizeEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());
        assert!(effect.uses_temporal_access());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("window_radius", ParamValue::Int(1));
        assert_eq!(effect.frames_needed(&params, 5.0), vec![4.0, 6.0]);

        let make = |v: f32| {
            let mut f = LinearFrame::try_new(16, 16).expect("frame");
            for px in f.pixels_mut() {
                *px = Rgba32F::new(v, v, v, 1.0);
            }
            f
        };
        let f4 = make(0.5);
        let f5 = make(0.25); // dark flicker dip
        let f6 = make(0.5);

        let temporal = [
            TemporalFrame {
                time: 4.0,
                frame: &f4,
            },
            TemporalFrame {
                time: 6.0,
                frame: &f6,
            },
        ];
        let inputs = RenderInputs {
            source: Some(&f5),
            temporal: &temporal,
            ..Default::default()
        };
        let mut out = LinearFrame::try_new(16, 16).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &inputs,
                &mut out,
                &params,
                &test_ctx(16, 16, 5.0),
                &mut pool,
            )
            .expect("render");

        let stabilized = out.get_pixel(8, 8).expect("px").r;
        assert!(
            stabilized > 0.35 && stabilized < 0.5,
            "expected dip to lift smoothly toward 0.5: {stabilized}"
        );
    }
}
