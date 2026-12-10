//! **Bulldog Privacy Mask** — Region-restricted pixelation or Gaussian blur anonymizer.
//!
//! Obscures faces, license plates, or sensitive screen regions inside a movable ellipse or
//! rounded rectangle with soft feathered edges and optional mask inversion.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, normalized_radius_to_pixels, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Privacy Mask utility.
pub const PRIVACY_MASK_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.privacy_mask";

const MASK_SHAPES: [&str; 2] = ["Ellipse", "Rounded Rectangle"];
const OBSCURE_MODES: [&str; 2] = ["Mosaic Blocks", "Gaussian Blur"];

/// Region-restricted mosaic/blur anonymization utility.
#[derive(Debug, Default)]
pub struct PrivacyMaskEffect;

impl EffectPlugin for PrivacyMaskEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PRIVACY_MASK_ID.to_owned(),
            label: "Bulldog Privacy Mask".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Positionable elliptical or rounded-rectangle privacy region applying resolution-independent mosaic pixelation or strong linear blur."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Obscure Style",
                    "Apply mosaic pixel blocks or smooth Gaussian blur inside the region",
                    0,
                    &OBSCURE_MODES,
                ),
                ParamDescriptor::choice(
                    "shape",
                    "Region Shape",
                    "Ellipse or rounded-rectangle mask geometry",
                    0,
                    &MASK_SHAPES,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Region Center",
                    "Normalized center position of the privacy mask",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "size",
                    "Region Size",
                    "Normalized width and height of the obscured area",
                    [0.24, 0.30],
                    [0.0, 0.0],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "strength",
                    "Block / Blur Size",
                    "Mosaic tile size or blur radius normalized to the shorter frame dimension",
                    0.032,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Edge Feather",
                    "Soft transition margin around the region boundary",
                    0.02,
                    0.0,
                    0.2,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert Region",
                    "Obscures everything outside the region instead of inside",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Master wet/dry blend (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let is_ellipse = params.get_choice("shape", 0, MASK_SHAPES.len()) == 0;
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Mask Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::box_corner("size", "Region Size", "center", true, [1.0, 1.0])
                    .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Box {
                center_handle: 0,
                size_param: "size".to_owned(),
                size_scale: [1.0, 1.0],
                ellipse: is_ellipse,
                color: [1.0, 0.78, 0.22, 0.85],
                dashed: false,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let strength = params.get_double("strength", 0.032, 0.0, 0.15);
        if mix <= 1e-6 || strength <= 1e-6 {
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
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let strength = params.get_double("strength", 0.032, 0.0, 0.15);
        if mix <= 1e-6 || strength <= 1e-6 {
            return output.copy_from(src);
        }

        let mode = params.get_choice("mode", 0, OBSCURE_MODES.len());
        let shape = params.get_choice("shape", 0, MASK_SHAPES.len());
        let center = params.get_point2d("center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let size = params.get_point2d("size", [0.24, 0.30], [0.0, 0.0], [1.5, 1.5]);
        let feather = params.get_double("feather", 0.02, 0.0, 0.2) as f32;
        let invert = params.get_bool("invert", false);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let mut obscured = pool.acquire(width, height)?;
        let res = (|| -> CoreResult<()> {
            let min_dim = width.min(height).max(1) as f32;
            let inv_w = safe_div_f32(1.0, width as f32, 1.0);
            let inv_h = safe_div_f32(1.0, height as f32, 1.0);

            if mode == 1 {
                let r_px = normalized_radius_to_pixels(strength, width, height, MAX_BLUR_RADIUS_PX);
                if r_px > 0 {
                    let mut scratch = pool.acquire(width, height)?;
                    let blur_res =
                        gaussian_approx_blur(src, &mut obscured, &mut scratch, r_px, ctx.abort);
                    pool.release(scratch);
                    blur_res?;
                } else {
                    obscured.copy_from(src)?;
                }
            } else {
                let block_px = ((strength as f32) * min_dim).max(2.0);
                let inv_block = safe_div_f32(1.0, block_px, 0.5);
                let du = block_px * 0.25 * inv_w;
                let dv = block_px * 0.25 * inv_h;

                render_rows_parallel(&mut obscured, ctx.abort, |y, row| {
                    let cy = ((y as f32 * inv_block).floor() + 0.5) * block_px;
                    let vc = (cy.clamp(0.0, (height - 1) as f32) + 0.5) * inv_h;
                    for (x, dst) in row.iter_mut().enumerate() {
                        let cx = ((x as f32 * inv_block).floor() + 0.5) * block_px;
                        let uc = (cx.clamp(0.0, (width - 1) as f32) + 0.5) * inv_w;
                        let s0 = src
                            .sample_bilinear(uc - du, vc - dv, true)
                            .sanitized()
                            .premultiply();
                        let s1 = src
                            .sample_bilinear(uc + du, vc - dv, true)
                            .sanitized()
                            .premultiply();
                        let s2 = src
                            .sample_bilinear(uc - du, vc + dv, true)
                            .sanitized()
                            .premultiply();
                        let s3 = src
                            .sample_bilinear(uc + du, vc + dv, true)
                            .sanitized()
                            .premultiply();
                        *dst = Rgba32F::new(
                            0.25 * (s0.r + s1.r + s2.r + s3.r),
                            0.25 * (s0.g + s1.g + s2.g + s3.g),
                            0.25 * (s0.b + s1.b + s2.b + s3.b),
                            0.25 * (s0.a + s1.a + s2.a + s3.a),
                        )
                        .unpremultiply();
                    }
                })?;
            }

            let hw = (size[0] * 0.5).max(1e-4);
            let hh = (size[1] * 0.5).max(1e-4);
            let corner_r = hw.min(hh) * 0.22;
            let f_span = feather.max(inv_h * 1.5);

            let src_px = src.pixels();
            let obs_px = obscured.pixels();
            let w_usize = width as usize;

            render_rows_parallel(output, ctx.abort, |y, out_row| {
                let v = (y as f32 + 0.5) * inv_h;
                let row_start = (y as usize).saturating_mul(w_usize);
                let Some(s_row) = src_px.get(row_start..row_start + w_usize) else {
                    return;
                };
                let Some(o_row) = obs_px.get(row_start..row_start + w_usize) else {
                    return;
                };

                for (x, ((sp, op), dst)) in s_row
                    .iter()
                    .zip(o_row.iter())
                    .zip(out_row.iter_mut())
                    .enumerate()
                {
                    let u = (x as f32 + 0.5) * inv_w;
                    let dx = (u - center[0]).abs();
                    let dy = (v - center[1]).abs();

                    let sdf = if shape == 0 {
                        let ex = dx / hw;
                        let ey = dy / hh;
                        ((ex * ex + ey * ey).sqrt() - 1.0) * hw.min(hh)
                    } else {
                        let qx = dx - (hw - corner_r);
                        let qy = dy - (hh - corner_r);
                        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                        let inside = qx.max(qy).min(0.0);
                        outside + inside - corner_r
                    };

                    let t = safe_clamp_f32((0.5 * f_span - sdf) / f_span, 0.0, 1.0);
                    let mut mask = t * t * (3.0 - 2.0 * t);
                    if invert {
                        mask = 1.0 - mask;
                    }
                    let w = mask * mix;
                    let base = sp.sanitized();
                    let obs = op.sanitized();
                    *dst = base.lerp(obs, w);
                }
            })
        })();

        pool.release(obscured);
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
            frame_time: 0.0,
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
    fn privacy_mask_obscures_center_while_leaving_corner_untouched() {
        let effect = PrivacyMaskEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("strength", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("strength", ParamValue::Double(0.12));
        params.insert("feather", ParamValue::Double(0.0));
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for y in 0..32 {
            for x in 0..32 {
                let c = if (x + y) % 2 == 0 { 1.0 } else { 0.0 };
                src.set_pixel(x, y, Rgba32F::new(c, c, c, 1.0));
            }
        }
        let mut out = LinearFrame::try_new(32, 32).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render");

        // Corner outside mask stays untouched (1.0 at (0, 0)).
        assert_eq!(out.get_pixel(0, 0).expect("corner").r, 1.0);
        // Center checkerboard is averaged by mosaic into mid-gray (~0.5).
        let center_r = out.get_pixel(16, 16).expect("center").r;
        assert!((center_r - 0.5).abs() < 0.25, "center={center_r}");
    }
}
