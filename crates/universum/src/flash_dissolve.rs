//! **Bulldog Flash Dissolve** — Linear-light HDR exposure and optical bloom transition.
//!
//! Crossfades `SourceFrom` into `SourceTo` while driving an exposure surge and optional
//! soft linear bloom peaking cleanly at `Transition = 0.5` (`sin(π·t)^curve`).

use core::f32::consts::PI;

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Flash Dissolve transition.
pub const FLASH_DISSOLVE_ID: &str = "br.com.bulldog.complements.universum.flash_dissolve";

/// Optical linear-light exposure flash and bloom transition.
#[derive(Debug, Default)]
pub struct FlashDissolveTransition;

impl EffectPlugin for FlashDissolveTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FLASH_DISSOLVE_ID.to_owned(),
            label: "Bulldog Flash Dissolve".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Linear-light optical dissolve with HDR exposure flash surge, optional soft bloom spread, and tintable peak."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from SourceFrom (0.0) to SourceTo (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "exposure_boost",
                    "Flash Exposure",
                    "Peak exposure gain in stops at the midpoint of the transition",
                    2.4,
                    0.0,
                    6.0,
                ),
                ParamDescriptor::double(
                    "bloom_radius",
                    "Bloom Spread",
                    "Optional soft optical bloom radius normalized to the shorter frame dimension",
                    0.02,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "peak_sharpness",
                    "Peak Curve",
                    "Controls how tightly the flash concentrates around the transition midpoint",
                    1.4,
                    0.4,
                    4.0,
                ),
                ParamDescriptor::rgba(
                    "flash_tint",
                    "Flash Tint",
                    "Color tint of the additive optical flash peak",
                    [1.0, 0.96, 0.88, 1.0],
                ),
                ParamDescriptor::double(
                    "flash_lift",
                    "Additive Wash",
                    "Direct additive optical light wash mixed at the flash peak",
                    0.35,
                    0.0,
                    2.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let t = params.get_double("Transition", 0.0, 0.0, 1.0);
        if t <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if t >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(from) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let t = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if t <= 1e-6 {
            return output.copy_from(from);
        }
        if t >= 1.0 - 1e-6 {
            return output.copy_from(to);
        }

        let exposure_stops = params.get_double("exposure_boost", 2.4, 0.0, 6.0) as f32;
        let bloom_norm = params.get_double("bloom_radius", 0.02, 0.0, 0.12);
        let peak_sharpness = params.get_double("peak_sharpness", 1.4, 0.4, 4.0) as f32;
        let tint = params.get_rgba("flash_tint", [1.0, 0.96, 0.88, 1.0]);
        let flash_lift = params.get_double("flash_lift", 0.35, 0.0, 2.0) as f32;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        // Smooth bell curve peaking at t = 0.5 and vanishing strictly at 0.0 and 1.0.
        let bell = safe_clamp_f32((t * PI).sin(), 0.0, 1.0).powf(peak_sharpness);
        let mix_t = t * t * (3.0 - 2.0 * t);
        let exp_gain = 2.0_f32.powf(exposure_stops * bell);
        let tint_r = tint[0];
        let tint_g = tint[1];
        let tint_b = tint[2];
        let wash = flash_lift * bell;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let same_dims = from.width() == to.width() && from.height() == to.height();

        let mut base_frame = pool.acquire(width, height)?;
        let res = (|| -> CoreResult<()> {
            let from_pixels = from.pixels();
            let to_pixels = to.pixels();
            let w_usize = width as usize;

            render_rows_parallel(&mut base_frame, ctx.abort, |y, out_row| {
                let row_start = (y as usize).saturating_mul(w_usize);
                let v = (y as f32 + 0.5) * inv_h;
                for (x, dst_px) in out_row.iter_mut().enumerate() {
                    let a = from_pixels
                        .get(row_start.saturating_add(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized();
                    let b = if same_dims {
                        to_pixels
                            .get(row_start.saturating_add(x))
                            .copied()
                            .unwrap_or(Rgba32F::TRANSPARENT)
                            .sanitized()
                    } else {
                        let u = (x as f32 + 0.5) * inv_w;
                        to.sample_bilinear(u, v, true).sanitized()
                    };

                    // Premultiplied linear crossfade prevents dark halos on transparent clips.
                    let mixed = a.premultiply().lerp(b.premultiply(), mix_t).unpremultiply();
                    let out_a = safe_clamp_f32(mixed.a, 0.0, 1.0);
                    if out_a <= 1e-6 {
                        *dst_px = Rgba32F::TRANSPARENT;
                    } else {
                        let r = (mixed.r * exp_gain + wash * tint_r).max(0.0);
                        let g = (mixed.g * exp_gain + wash * tint_g).max(0.0);
                        let b_ch = (mixed.b * exp_gain + wash * tint_b).max(0.0);
                        *dst_px = Rgba32F::new(r, g, b_ch, out_a);
                    }
                }
            })?;

            let radius_px = normalized_radius_to_pixels(
                bloom_norm * f64::from(bell),
                width,
                height,
                MAX_BLUR_RADIUS_PX,
            );
            if radius_px == 0 {
                return output.copy_from(&base_frame);
            }

            let mut blurred = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let blur_res = gaussian_approx_blur(
                &base_frame,
                &mut blurred,
                &mut scratch,
                radius_px,
                ctx.abort,
            );
            pool.release(scratch);

            let combine_res = if blur_res.is_ok() {
                let base_px = base_frame.pixels();
                let blur_px = blurred.pixels();
                let bloom_w = safe_clamp_f32(bell * 0.65, 0.0, 0.85);
                render_rows_parallel(output, ctx.abort, |y, out_row| {
                    let start = (y as usize).saturating_mul(w_usize);
                    let Some(b_row) = base_px.get(start..start + w_usize) else {
                        return;
                    };
                    let Some(g_row) = blur_px.get(start..start + w_usize) else {
                        return;
                    };
                    for ((bp, gp), dst) in b_row.iter().zip(g_row.iter()).zip(out_row.iter_mut()) {
                        let a = safe_clamp_f32(bp.a.max(gp.a * bloom_w), 0.0, 1.0);
                        if a <= 1e-6 {
                            *dst = Rgba32F::TRANSPARENT;
                        } else {
                            *dst = Rgba32F::new(
                                (bp.r + gp.r * bloom_w * tint_r).max(0.0),
                                (bp.g + gp.g * bloom_w * tint_g).max(0.0),
                                (bp.b + gp.b * bloom_w * tint_b).max(0.0),
                                a,
                            );
                        }
                    }
                })
            } else {
                blur_res
            };
            pool.release(blurred);
            combine_res
        })();

        pool.release(base_frame);
        res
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
            frame_time: 1.0,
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
    fn flash_dissolve_identity_and_midpoint_exposure_surge() {
        let effect = FlashDissolveTransition;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let mut from = LinearFrame::try_new(24, 24).expect("from");
        let mut to = LinearFrame::try_new(24, 24).expect("to");
        for px in from.pixels_mut() {
            *px = Rgba32F::new(0.2, 0.25, 0.3, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.3, 0.2, 0.15, 1.0);
        }

        params.insert("Transition", ParamValue::Double(0.5));
        let mut out = LinearFrame::try_new(24, 24).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out,
                &params,
                &test_ctx(24, 24),
                &mut pool,
            )
            .expect("render mid");

        let mid = out.get_pixel(12, 12).expect("mid");
        assert!(
            mid.r > 0.8 && mid.g > 0.7,
            "expected bright HDR flash peak: {mid:?}"
        );
    }

    #[test]
    fn flash_dissolve_handles_hostile_inputs() {
        let effect = FlashDissolveTransition;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.5));
        params.insert("exposure_boost", ParamValue::Double(f64::INFINITY));
        params.insert("bloom_radius", ParamValue::Double(f64::NAN));

        let mut from = LinearFrame::try_new(1, 1).expect("from");
        let mut to = LinearFrame::try_new(1, 1).expect("to");
        from.set_pixel(0, 0, Rgba32F::new(f32::NAN, 0.2, 0.3, 1.0));
        to.set_pixel(0, 0, Rgba32F::new(0.4, f32::INFINITY, 0.2, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out,
                &params,
                &test_ctx(1, 1),
                &mut pool,
            )
            .expect("hostile 1x1");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
