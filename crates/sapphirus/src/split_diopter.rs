//! **Bulldog Split Diopter** — Physical split-field diopter cinema lens simulation.
//!
//! Splits the image along a rotatable soft optical seam: one hemisphere stays sharp while
//! the diopter side receives smooth linear optical defocus, subtle refractive magnification,
//! and faint glass-edge dispersion right along the transition boundary.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Split Diopter optical lens effect.
pub const SPLIT_DIOPTER_ID: &str = "br.com.bulldog.complements.sapphirus.split_diopter";

/// Physical split-field diopter lens simulator with soft glass seam and optical refraction.
#[derive(Debug, Default)]
pub struct SplitDiopterEffect;

impl EffectPlugin for SplitDiopterEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPLIT_DIOPTER_ID.to_owned(),
            label: "Bulldog Split Diopter".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Simulates a physical split-field cinema diopter glass attachment with rotatable optical seam, half-frame defocus, subtle refraction, and chromatic fringe."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Seam Position",
                    "Normalized anchor point on the split-diopter glass seam",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Seam Angle",
                    "Orientation angle of the diopter split line in degrees (0 = vertical seam)",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "blur_radius",
                    "Diopter Defocus",
                    "Optical defocus blur radius on the diopter half normalized to frame height",
                    0.018,
                    0.0,
                    0.10,
                ),
                ParamDescriptor::double(
                    "seam_softness",
                    "Seam Blur Width",
                    "Soft out-of-focus transition band across the physical glass edge",
                    0.08,
                    0.005,
                    0.35,
                ),
                ParamDescriptor::double(
                    "refraction",
                    "Glass Refraction",
                    "Subtle optical magnification/shift across the diopter glass half",
                    0.025,
                    -0.10,
                    0.10,
                ),
                ParamDescriptor::double(
                    "seam_fringe",
                    "Seam Chromatic Fringe",
                    "Subtle spectral dispersion along the physical diopter seam",
                    0.006,
                    0.0,
                    0.025,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and split-diopter lens output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Seam Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::angle(
                    "angle_deg",
                    "Seam Angle",
                    Some("center"),
                    [0.5, 0.5],
                    0.20,
                    0.0,
                )
                .with_color([1.0, 0.80, 0.22, 1.0]),
                OverlayHandle::radius(
                    "seam_softness",
                    "Seam Softness",
                    Some("center"),
                    [0.5, 0.5],
                    90.0,
                    1.0,
                )
                .with_color([0.45, 0.92, 0.72, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::SpanLine {
                anchor_handle: Some(0),
                anchor_fallback: [0.5, 0.5],
                angle_param: Some("angle_deg".to_owned()),
                angle_offset_deg: 90.0,
                half_length: 0.55,
                color: [0.18, 0.90, 1.0, 0.85],
                dashed: false,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let blur = params.get_double("blur_radius", 0.018, 0.0, 0.10);
        let refr = params.get_double("refraction", 0.025, -0.10, 0.10);
        let fringe = params.get_double("seam_fringe", 0.006, 0.0, 0.025);
        if mix <= 1e-6 || (blur <= 1e-6 && refr.abs() <= 1e-6 && fringe <= 1e-6) {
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
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let angle_rad = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let blur_norm = params.get_double("blur_radius", 0.018, 0.0, 0.10);
        let seam_soft = params.get_double("seam_softness", 0.08, 0.005, 0.35) as f32;
        let refraction = params.get_double("refraction", 0.025, -0.10, 0.10) as f32;
        let seam_fringe = params.get_double("seam_fringe", 0.006, 0.0, 0.025) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let blur_px = normalized_radius_to_pixels(blur_norm, width, height, MAX_BLUR_RADIUS_PX);
        let blurred_opt = if blur_px > 0 {
            let mut dst = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let res = gaussian_approx_blur(src, &mut dst, &mut scratch, blur_px, ctx.abort);
            pool.release(scratch);
            if let Err(err) = res {
                pool.release(dst);
                return Err(err);
            }
            Some(dst)
        } else {
            None
        };

        let diopter_src = blurred_opt.as_ref().unwrap_or(src);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        // Normal pointing from sharp half into diopter half (angle=0 -> +X right half is diopter).
        let (sin_a, cos_a) = angle_rad.sin_cos();

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;

                let dx = (u - cx) * aspect;
                let dy = v - cy;
                let signed_d = dx * cos_a + dy * sin_a;

                let t = safe_clamp_f32(signed_d / seam_soft + 0.5, 0.0, 1.0);
                let mask = t * t * (3.0 - 2.0 * t);

                if mask <= 1e-5 {
                    *o = clean;
                    continue;
                }

                // Subtle refractive shift & optical seam chromatic dispersion.
                let seam_peak = 4.0 * mask * (1.0 - mask);
                let shift = (refraction * mask) + (refraction * 0.4 * seam_peak);
                let base_u = safe_clamp_f32(u - cos_a * shift * inv_aspect, 0.0, 1.0);
                let base_v = safe_clamp_f32(v - sin_a * shift, 0.0, 1.0);

                let diopter_px = if seam_fringe > 1e-5 && seam_peak > 1e-4 {
                    let df = seam_fringe * seam_peak;
                    let du = cos_a * df * inv_aspect;
                    let dv = sin_a * df;
                    let pr = diopter_src
                        .sample_bilinear(
                            safe_clamp_f32(base_u + du, 0.0, 1.0),
                            safe_clamp_f32(base_v + dv, 0.0, 1.0),
                            true,
                        )
                        .sanitized();
                    let pg = diopter_src
                        .sample_bilinear(base_u, base_v, true)
                        .sanitized();
                    let pb = diopter_src
                        .sample_bilinear(
                            safe_clamp_f32(base_u - du, 0.0, 1.0),
                            safe_clamp_f32(base_v - dv, 0.0, 1.0),
                            true,
                        )
                        .sanitized();
                    Rgba32F::new(pr.r, pg.g, pb.b, pg.a)
                } else {
                    diopter_src
                        .sample_bilinear(base_u, base_v, true)
                        .sanitized()
                };

                let blended = clean.lerp(diopter_px, mask);
                *o = if mix >= 1.0 - 1e-6 {
                    blended
                } else {
                    clean.lerp(blended, mix)
                };
            }
        });

        if let Some(buf) = blurred_opt {
            pool.release(buf);
        }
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
    fn split_diopter_keeps_left_sharp_blurs_right_and_respects_identity() {
        let effect = SplitDiopterEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        // High-frequency vertical stripes across entire frame.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 24).unwrap();
        for y in 0..24u32 {
            for x in 0..48u32 {
                let v = if x % 2 == 0 { 1.0 } else { 0.0 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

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
        active.insert("blur_radius", ParamValue::Double(0.09));
        active.insert("refraction", ParamValue::Double(0.0));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        let sharp_diff = (out.get_pixel(4, 12).unwrap().r - out.get_pixel(5, 12).unwrap().r).abs();
        let soft_diff = (out.get_pixel(42, 12).unwrap().r - out.get_pixel(43, 12).unwrap().r).abs();
        assert!(
            sharp_diff > 0.9 && soft_diff < 0.15,
            "left should remain crisp while right blurs: sharp={sharp_diff} soft={soft_diff}"
        );
    }
}
