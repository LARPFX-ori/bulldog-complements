//! Multi-clip linear-light edge wrap for realistic foreground/background compositing.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

/// OpenFX identifier for the Continuus Light Wrap multi-clip compositing effect.
pub const LIGHT_WRAP_ID: &str = "br.com.bulldog.complements.continuus.light_wrap";

const WRAP_BLEND_MODES: [&str; 3] = ["Linear Add", "Screen", "Wrap Only"];
const DEFAULT_WRAP_TINT: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

/// Linear-light background wrap around foreground alpha edges (`Source` + optional `Background`).
#[derive(Debug, Default)]
pub struct LightWrapEffect;

impl EffectPlugin for LightWrapEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LIGHT_WRAP_ID.to_owned(),
            label: "Bulldog Light Wrap".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Diffuses luminous energy from the optional Background clip inward over foreground alpha cutout edges in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Strength of background light spilled onto foreground edges (0 = off)",
                    0.85,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Wrap Width",
                    "Inward diffusion width normalized to the shorter frame dimension",
                    0.025,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "bg_blur",
                    "Background Softness",
                    "Pre-blur applied to background light before edge diffusion",
                    0.015,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "luma_threshold",
                    "Luma Threshold",
                    "Minimum linear background luminance that contributes to wrap",
                    0.15,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Wrap Tint",
                    "Linear color multiplier applied to the wrapped light",
                    DEFAULT_WRAP_TINT,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Output Mode",
                    "Composite wrap onto foreground (Linear Add / Screen) or output Wrap Only",
                    0,
                    &WRAP_BLEND_MODES,
                ),
            ],
        }
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![AuxClipDescriptor::optional("Background")]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mode = params.get_choice("blend_mode", 0, WRAP_BLEND_MODES.len());
        let intensity = params.get_double("intensity", 0.85, 0.0, 4.0);
        let radius = params.get_double("radius", 0.025, 0.0, 0.15);
        if mode != 2 && (intensity <= 1e-6 || radius <= 1e-6) {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(fg) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let intensity = params.get_double("intensity", 0.85, 0.0, 4.0) as f32;
        let radius_norm = params.get_double("radius", 0.025, 0.0, 0.15);
        let bg_blur_norm = params.get_double("bg_blur", 0.015, 0.0, 0.15);
        let threshold = params.get_double("luma_threshold", 0.15, 0.0, 2.0) as f32;
        let [tr, tg, tb, _] = params.get_rgba("tint", DEFAULT_WRAP_TINT);
        let mode = params.get_choice("blend_mode", 0, WRAP_BLEND_MODES.len());

        let width = fg.width();
        let height = fg.height();
        output.resize_clear(width, height)?;

        let Some(bg) = inputs.aux_clip("Background") else {
            // Safe fallback when Background clip is not connected.
            return if mode == 2 {
                Ok(())
            } else {
                output.copy_from(fg)
            };
        };

        let wrap_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        if intensity <= 1e-6 || wrap_px == 0 {
            return if mode == 2 {
                Ok(())
            } else {
                output.copy_from(fg)
            };
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let w_usize = width as usize;
        let fg_pixels = fg.pixels();

        // Step 1: Resample Background to FG dimensions and apply threshold.
        let mut bg_light = pool.acquire(width, height)?;
        let bg_res = render_rows_parallel(&mut bg_light, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, px) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let s = bg.sample_bilinear(u, v, true).sanitized();
                let luma = s.luma_rec709().max(0.0);
                let gain = if luma > threshold && luma > 1e-6 {
                    ((luma - threshold) / luma) * s.a
                } else {
                    0.0
                };
                // Store alpha = 1.0 so Gaussian diffusion spreads RGB energy cleanly.
                *px = Rgba32F::new(
                    s.r.max(0.0) * gain,
                    s.g.max(0.0) * gain,
                    s.b.max(0.0) * gain,
                    1.0,
                );
            }
        });
        if let Err(err) = bg_res {
            pool.release(bg_light);
            return Err(err);
        }

        // Optional background pre-soften before matte occlusion.
        let bg_blur_px =
            normalized_radius_to_pixels(bg_blur_norm, width, height, MAX_BLUR_RADIUS_PX);
        let mut scratch = pool.acquire(width, height)?;
        let bg_prepared = if bg_blur_px > 0 {
            let mut softened = pool.acquire(width, height)?;
            let blur_res = gaussian_approx_blur(
                &bg_light,
                &mut softened,
                &mut scratch,
                bg_blur_px,
                ctx.abort,
            );
            pool.release(bg_light);
            if let Err(err) = blur_res {
                pool.release(softened);
                pool.release(scratch);
                return Err(err);
            }
            softened
        } else {
            bg_light
        };

        // Step 2: Mask background light to exterior of foreground cutout `(1 - fg.a)`.
        let mut exterior = pool.acquire(width, height)?;
        let prep_pixels = bg_prepared.pixels();
        let ext_res = render_rows_parallel(&mut exterior, ctx.abort, |y, row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(f_row), Some(b_row)) =
                (fg_pixels.get(range.clone()), prep_pixels.get(range))
            {
                for ((f, b), o) in f_row.iter().zip(b_row.iter()).zip(row.iter_mut()) {
                    let inv_a = safe_clamp_f32(1.0 - f.sanitized().a, 0.0, 1.0);
                    *o = Rgba32F::new(b.r * inv_a, b.g * inv_a, b.b * inv_a, 1.0);
                }
            }
        });
        pool.release(bg_prepared);
        if let Err(err) = ext_res {
            pool.release(exterior);
            pool.release(scratch);
            return Err(err);
        }

        // Step 3: Diffuse exterior background light inward over the foreground edges.
        let mut diffused = pool.acquire(width, height)?;
        let diff_res =
            gaussian_approx_blur(&exterior, &mut diffused, &mut scratch, wrap_px, ctx.abort);
        pool.release(exterior);
        pool.release(scratch);
        if let Err(err) = diff_res {
            pool.release(diffused);
            return Err(err);
        }

        // Step 4: Composite wrapped light strictly inside the foreground silhouette.
        let diff_pixels = diffused.pixels();
        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(f_row), Some(d_row)) =
                (fg_pixels.get(range.clone()), diff_pixels.get(range))
            {
                for ((f, d), o) in f_row.iter().zip(d_row.iter()).zip(out_row.iter_mut()) {
                    let clean_f = f.sanitized();
                    if clean_f.a <= 1e-6 {
                        *o = Rgba32F::TRANSPARENT;
                        continue;
                    }
                    let wr = d.r.max(0.0) * intensity * tr.max(0.0);
                    let wg = d.g.max(0.0) * intensity * tg.max(0.0);
                    let wb = d.b.max(0.0) * intensity * tb.max(0.0);

                    *o = match mode {
                        1 => {
                            // HDR-safe linear screen
                            let sr = clean_f.r + wr * (1.0 - clean_f.r.min(1.0));
                            let sg = clean_f.g + wg * (1.0 - clean_f.g.min(1.0));
                            let sb = clean_f.b + wb * (1.0 - clean_f.b.min(1.0));
                            Rgba32F::new(sr, sg, sb, clean_f.a)
                        }
                        2 => {
                            let wa = safe_clamp_f32(wr.max(wg).max(wb) * clean_f.a, 0.0, 1.0);
                            if wa <= 1e-6 {
                                Rgba32F::TRANSPARENT
                            } else {
                                Rgba32F::new(wr, wg, wb, wa)
                            }
                        }
                        _ => {
                            Rgba32F::new(clean_f.r + wr, clean_f.g + wg, clean_f.b + wb, clean_f.a)
                        }
                    };
                }
            }
        });
        pool.release(diffused);
        comp_res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        AuxFrame, BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn light_wrap_spills_bright_background_onto_foreground_edges_only() {
        let effect = LightWrapEffect;
        let mut pool = BufferPool::new();
        let mut fg = pool.acquire(32, 32).unwrap();
        let mut bg = pool.acquire(32, 32).unwrap();

        // Dark opaque square in center [10..22, 10..22], transparent outside.
        fg.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 10..22u32 {
            for x in 10..22u32 {
                fg.set_pixel(x, y, Rgba32F::new(0.05, 0.05, 0.05, 1.0));
            }
        }
        // Bright warm background everywhere.
        bg.pixels_mut().fill(Rgba32F::new(2.0, 1.2, 0.4, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let aux = [AuxFrame {
            name: "Background",
            frame: &bg,
        }];
        let inputs = RenderInputs {
            source: Some(&fg),
            aux: &aux,
            ..Default::default()
        };
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(1.0));
        params.insert("radius", ParamValue::Double(0.08));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Exterior stays strictly transparent.
        assert_eq!(out.get_pixel(2, 2).unwrap(), Rgba32F::TRANSPARENT);
        // Foreground border gets warm wrapped light, brighter than deep interior.
        let edge = out.get_pixel(10, 16).unwrap();
        let center = out.get_pixel(16, 16).unwrap();
        assert!(edge.r > center.r + 0.15, "edge={edge:?} center={center:?}");
        assert!(edge.r > edge.g && edge.g > edge.b, "warm tint: {edge:?}");
    }
}
