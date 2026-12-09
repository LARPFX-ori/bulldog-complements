//! **Bulldog RGB Time Shift** — Independent temporal channel offset (Harris shutter effect).
//!
//! Samples Red, Green, and Blue channels from distinct timeline frame offsets so static
//! regions remain color-accurate while moving subjects split into vivid chromatic silhouettes.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Continuus RGB Time Shift effect.
pub const RGB_TIME_SHIFT_ID: &str = "br.com.bulldog.complements.continuus.rgb_time_shift";

/// Independent per-channel temporal frame offset effect.
#[derive(Debug, Default)]
pub struct RgbTimeShiftEffect;

impl EffectPlugin for RgbTimeShiftEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: RGB_TIME_SHIFT_ID.to_owned(),
            label: "Bulldog RGB Time Shift".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Independent temporal offsets for Red, Green, and Blue channels creating classic chromatic motion separation on moving objects."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "red_offset",
                    "Red Frame Offset",
                    "Timeline offset in frames for the Red channel",
                    -2,
                    -12,
                    12,
                ),
                ParamDescriptor::int(
                    "green_offset",
                    "Green Frame Offset",
                    "Timeline offset in frames for the Green channel",
                    0,
                    -12,
                    12,
                ),
                ParamDescriptor::int(
                    "blue_offset",
                    "Blue Frame Offset",
                    "Timeline offset in frames for the Blue channel",
                    2,
                    -12,
                    12,
                ),
                ParamDescriptor::choice(
                    "alpha_source",
                    "Alpha Source",
                    "Whether alpha follows the current frame or the maximum across shifted channels",
                    0,
                    &["Current Frame", "Union (Max Alpha)"],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and time-shifted RGB channels (1.0)",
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
        let r_off = params.get_int("red_offset", -2, -12, 12);
        let g_off = params.get_int("green_offset", 0, -12, 12);
        let b_off = params.get_int("blue_offset", 2, -12, 12);
        let t = sanitize_f64(frame_time, 0.0);

        let mut needed = Vec::with_capacity(3);
        for off in [r_off, g_off, b_off] {
            if off != 0 {
                let target = t + f64::from(off);
                if !needed
                    .iter()
                    .any(|existing: &f64| (*existing - target).abs() < 1e-6)
                {
                    needed.push(target);
                }
            }
        }
        needed
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let r_off = params.get_int("red_offset", -2, -12, 12);
        let g_off = params.get_int("green_offset", 0, -12, 12);
        let b_off = params.get_int("blue_offset", 2, -12, 12);
        if mix <= 1e-6 || (r_off == 0 && g_off == 0 && b_off == 0) {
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
        let r_off = params.get_int("red_offset", -2, -12, 12);
        let g_off = params.get_int("green_offset", 0, -12, 12);
        let b_off = params.get_int("blue_offset", 2, -12, 12);
        let alpha_mode = params.get_choice("alpha_source", 0, 2);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if mix <= 1e-6 || (r_off == 0 && g_off == 0 && b_off == 0) {
            return output.copy_from(src);
        }

        let t = sanitize_f64(ctx.frame_time, 0.0);
        let resolve = |off: i32| -> &LinearFrame {
            if off == 0 {
                src
            } else {
                inputs
                    .temporal_frame(t + f64::from(off), 0.45)
                    .unwrap_or(src)
            }
        };

        let frame_r = resolve(r_off);
        let frame_g = resolve(g_off);
        let frame_b = resolve(b_off);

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

                let sample = |f: &LinearFrame| -> Rgba32F {
                    if f.width() == width && f.height() == height {
                        f.get_pixel_clamped(x as i32, y as i32).sanitized()
                    } else {
                        f.sample_bilinear(u, v, true).sanitized()
                    }
                };

                let pr = sample(frame_r);
                let pg = sample(frame_g);
                let pb = sample(frame_b);

                let out_a = if alpha_mode == 1 {
                    safe_clamp_f32(pr.a.max(pg.a).max(pb.a), 0.0, 1.0)
                } else {
                    base.a
                };

                let shifted = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(pr.r, pg.g, pb.b, out_a)
                };

                *dst = if mix >= 1.0 - 1e-6 {
                    shifted
                } else {
                    base.lerp(shifted, mix)
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, PreMultiplication, RectD, RectI, TemporalFrame,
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
    fn rgb_time_shift_separates_channels_across_frames() {
        let effect = RgbTimeShiftEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());
        assert!(effect.uses_temporal_access());

        let params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.frames_needed(&params, 10.0), vec![8.0, 12.0]);

        let mut f8 = LinearFrame::try_new(8, 8).expect("f8");
        let mut f10 = LinearFrame::try_new(8, 8).expect("f10");
        let mut f12 = LinearFrame::try_new(8, 8).expect("f12");
        for px in f8.pixels_mut() {
            *px = Rgba32F::new(0.9, 0.1, 0.1, 1.0);
        }
        for px in f10.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.8, 0.1, 1.0);
        }
        for px in f12.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.1, 0.7, 1.0);
        }

        let temporal = [
            TemporalFrame {
                time: 8.0,
                frame: &f8,
            },
            TemporalFrame {
                time: 12.0,
                frame: &f12,
            },
        ];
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

        let p = out.get_pixel(4, 4).expect("px");
        assert!((p.r - 0.9).abs() < 1e-5);
        assert!((p.g - 0.8).abs() < 1e-5);
        assert!((p.b - 0.7).abs() < 1e-5);
    }
}
