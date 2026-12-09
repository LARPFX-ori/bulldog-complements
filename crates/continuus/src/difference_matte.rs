//! **Bulldog Difference Matte** — Perceptual multi-clip clean-plate difference keyer.
//!
//! Compares `Source` against an optional `CleanPlate` clip in perceptual luminance/chroma space
//! to isolate moving foreground subjects with soft anti-aliased edges and optional matte blur.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

/// OpenFX identifier for the Continuus Difference Matte effect.
pub const DIFFERENCE_MATTE_ID: &str = "br.com.bulldog.complements.continuus.difference_matte";

const VIEW_MODES: [&str; 2] = ["Final Composite", "Matte Only"];

/// Multi-clip difference matte extractor (`Source` + optional `CleanPlate`).
#[derive(Debug, Default)]
pub struct DifferenceMatteEffect;

#[inline]
fn perceptual_rgb(px: Rgba32F) -> (f32, f32, f32) {
    // Fast monotonic gamma-like compression so dark noise does not dominate HDR differences.
    (
        safe_clamp_f32(px.r, 0.0, 16.0).sqrt(),
        safe_clamp_f32(px.g, 0.0, 16.0).sqrt(),
        safe_clamp_f32(px.b, 0.0, 16.0).sqrt(),
    )
}

#[inline]
fn perceptual_distance(a: Rgba32F, b: Rgba32F, luma_weight: f32) -> f32 {
    let (ar, ag, ab) = perceptual_rgb(a);
    let (br, bg, bb) = perceptual_rgb(b);

    let ay = 0.2126 * ar + 0.7152 * ag + 0.0722 * ab;
    let by = 0.2126 * br + 0.7152 * bg + 0.0722 * bb;

    let dy = (ay - by).abs();
    let d_cb = (ab - ay) - (bb - by);
    let d_cr = (ar - ay) - (br - by);
    let dc = d_cb.hypot(d_cr);

    luma_weight * dy + (1.0 - 0.5 * luma_weight) * dc
}

impl EffectPlugin for DifferenceMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DIFFERENCE_MATTE_ID.to_owned(),
            label: "Bulldog Difference Matte".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Extracts a foreground alpha matte by measuring perceptual color distance between Source and an optional CleanPlate clip with tolerance, softness, and matte feathering."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::double(
                    "tolerance",
                    "Tolerance",
                    "Color distance threshold below which pixels are treated as background",
                    0.12,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Smooth transition band above tolerance for anti-aliased foreground edges",
                    0.08,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "luma_weight",
                    "Luminance Weight",
                    "Weight of brightness differences relative to chromaticity differences",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Matte Feather",
                    "Normalized Gaussian smoothing radius applied to the extracted alpha matte",
                    0.0,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert Matte",
                    "Keeps pixels matching the clean plate instead of the differing foreground",
                    false,
                ),
                ParamDescriptor::choice(
                    "view_mode",
                    "Output View",
                    "Composite alpha onto Source or inspect the extracted grayscale matte",
                    0,
                    &VIEW_MODES,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original Source (0.0) and keyed output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![AuxClipDescriptor::optional("CleanPlate")]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let view_mode = params.get_choice("view_mode", 0, VIEW_MODES.len());
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if view_mode == 0 && mix <= 1e-6 {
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
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let tolerance = params.get_double("tolerance", 0.12, 0.0, 1.0) as f32;
        let softness = params.get_double("softness", 0.08, 0.0, 0.5) as f32;
        let luma_weight = params.get_double("luma_weight", 0.5, 0.0, 1.0) as f32;
        let feather_norm = params.get_double("feather", 0.0, 0.0, 0.04);
        let invert = params.get_bool("invert", false);
        let view_mode = params.get_choice("view_mode", 0, VIEW_MODES.len());
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if view_mode == 0 && mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        // Safe fallback when CleanPlate is disconnected: preserve foreground matte cleanly.
        let Some(plate) = inputs.aux_clip("CleanPlate") else {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        let clean = s.sanitized();
                        let m = if invert { 0.0 } else { clean.a };
                        *o = if view_mode == 1 {
                            Rgba32F::new(m, m, m, 1.0)
                        } else {
                            let new_a = safe_clamp_f32(clean.a * (1.0 - mix + mix * m), 0.0, 1.0);
                            if new_a <= 1e-6 {
                                Rgba32F::TRANSPARENT
                            } else {
                                Rgba32F::new(clean.r, clean.g, clean.b, new_a)
                            }
                        };
                    }
                }
            });
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let feather_px =
            normalized_radius_to_pixels(feather_norm, width, height, MAX_BLUR_RADIUS_PX);

        // Compute raw matte into a pooled buffer so optional Gaussian feathering is seamless.
        let mut matte_buf = pool.acquire(width, height)?;
        let raw_res = render_rows_parallel(&mut matte_buf, ctx.abort, |y, m_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, m_px)) in s_row.iter().zip(m_row.iter_mut()).enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    let clean = s.sanitized();
                    let ref_px = plate.sample_bilinear(u, v, true).sanitized();
                    let dist = perceptual_distance(clean, ref_px, luma_weight);
                    let fg = if softness <= 1e-6 {
                        if dist > tolerance { 1.0 } else { 0.0 }
                    } else {
                        let t = safe_clamp_f32((dist - tolerance) / softness, 0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    };
                    let val = if invert { 1.0 - fg } else { fg };
                    *m_px = Rgba32F::new(val, val, val, 1.0);
                }
            }
        });
        if let Err(err) = raw_res {
            pool.release(matte_buf);
            return Err(err);
        }

        let final_matte = if feather_px > 0 {
            let mut blurred = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let blur_res = gaussian_approx_blur(
                &matte_buf,
                &mut blurred,
                &mut scratch,
                feather_px,
                ctx.abort,
            );
            pool.release(matte_buf);
            pool.release(scratch);
            if let Err(err) = blur_res {
                pool.release(blurred);
                return Err(err);
            }
            blurred
        } else {
            matte_buf
        };

        let matte_pixels = final_matte.pixels();
        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(m_row)) =
                (src_pixels.get(range.clone()), matte_pixels.get(range))
            {
                for ((s, m_px), o) in s_row.iter().zip(m_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    let m = safe_clamp_f32(m_px.r, 0.0, 1.0);
                    *o = if view_mode == 1 {
                        Rgba32F::new(m, m, m, 1.0)
                    } else {
                        let new_a = safe_clamp_f32(clean.a * (1.0 - mix + mix * m), 0.0, 1.0);
                        if new_a <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(clean.r, clean.g, clean.b, new_a)
                        }
                    };
                }
            }
        });
        pool.release(final_matte);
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
    fn difference_matte_isolates_foreground_from_clean_plate_and_respects_identity() {
        let effect = DifferenceMatteEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut plate = pool.acquire(24, 24).unwrap();
        let mut src = pool.acquire(24, 24).unwrap();
        let bg = Rgba32F::new(0.2, 0.35, 0.5, 1.0);
        let fg = Rgba32F::new(0.9, 0.15, 0.1, 1.0);
        plate.pixels_mut().fill(bg);
        src.pixels_mut().fill(bg);
        for y in 8..16u32 {
            for x in 8..16u32 {
                src.set_pixel(x, y, fg);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let aux = [AuxFrame {
            name: "CleanPlate",
            frame: &plate,
        }];
        let inputs = RenderInputs {
            source: Some(&src),
            aux: &aux,
            ..Default::default()
        };

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Matching background becomes transparent; differing foreground stays opaque red.
        assert_eq!(out.get_pixel(2, 2).unwrap(), Rgba32F::TRANSPARENT);
        let center = out.get_pixel(12, 12).unwrap();
        assert!(center.a > 0.98 && center.r > 0.85, "{center:?}");

        // Invert flips background opaque and foreground transparent.
        let mut inv = active.clone();
        inv.insert("invert", ParamValue::Bool(true));
        effect
            .render(&inputs, &mut out, &inv, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(2, 2).unwrap().a > 0.98);
        assert_eq!(out.get_pixel(12, 12).unwrap(), Rgba32F::TRANSPARENT);

        // Matte Only view outputs opaque white on foreground, black on background.
        let mut matte_p = active;
        matte_p.insert("view_mode", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &matte_p, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(12, 12).unwrap().r > 0.98);
        assert!(out.get_pixel(2, 2).unwrap().r < 0.02);
    }
}
