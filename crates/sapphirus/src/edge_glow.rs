//! **Bulldog Edge Glow** — Linear-light Sobel edge extraction with HDR optical bloom.
//!
//! Computes resolution-independent RGBA Sobel edge magnitude, thresholds strong contours,
//! blurs the emitted edge map in linear space, and composites additively or via screen.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Edge Glow effect.
pub const EDGE_GLOW_ID: &str = "br.com.bulldog.complements.sapphirus.edge_glow";

/// Linear-light edge detection and neon optical glow effect.
#[derive(Debug, Default)]
pub struct EdgeGlowEffect;

impl EdgeGlowEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 1.15, 0.0, 5.0);
        let radius = params.get_double("glow_radius", 0.016, 0.0, 0.15);
        let mode = params.get_choice("blend_mode", 0, 3);
        if mode != 2 && intensity <= 1e-6 {
            return 0.0;
        }
        if radius <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for EdgeGlowEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: EDGE_GLOW_ID.to_owned(),
            label: "Bulldog Edge Glow".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Sobel contour extraction combined with linear-light HDR optical glow for neon outlines and luminous edge highlights."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Glow Intensity",
                    "Emission gain of the glowing contour halo",
                    1.15,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Edge Threshold",
                    "Minimum edge gradient magnitude required to emit glow",
                    0.12,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "glow_radius",
                    "Glow Spread",
                    "Optical bloom radius normalized to the shorter frame dimension",
                    0.016,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "edge_thickness",
                    "Edge Step",
                    "Resolution-independent Sobel sampling step relative to frame height",
                    0.0022,
                    0.0005,
                    0.012,
                ),
                ParamDescriptor::double(
                    "color_preserve",
                    "Source Color Mix",
                    "0.0 uses pure Glow Color; 1.0 tints edges with the underlying source image colors",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "glow_color",
                    "Glow Color",
                    "Linear RGBA tint applied to emitted edge light",
                    [0.22, 0.82, 1.0, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How glowing contours composite over the source frame",
                    0,
                    &["Add (Linear)", "Screen", "Edges Only"],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mode = params.get_choice("blend_mode", 0, 3);
        let intensity = params.get_double("intensity", 1.15, 0.0, 5.0);
        if mode != 2 && intensity <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::radius_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::radius_padding(render_window, params);
        render_window.expand(pad, pad)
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
        let intensity = params.get_double("intensity", 1.15, 0.0, 5.0) as f32;
        let mode = params.get_choice("blend_mode", 0, 3);
        if mode != 2 && intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let threshold = params.get_double("threshold", 0.12, 0.0, 1.0) as f32;
        let radius_norm = params.get_double("glow_radius", 0.016, 0.0, 0.15);
        let step_norm = params.get_double("edge_thickness", 0.0022, 0.0005, 0.012) as f32;
        let color_preserve = params.get_double("color_preserve", 0.35, 0.0, 1.0) as f32;
        let col = params.get_rgba("glow_color", [0.22, 0.82, 1.0, 1.0]);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let min_dim = width.min(height).max(1) as f32;
        let step_px = (step_norm * min_dim).round().clamp(1.0, 12.0) as i32;

        let mut edge_buf = pool.acquire(width, height)?;
        let mut glow_buf = pool.acquire(width, height)?;

        let res = (|| -> CoreResult<()> {
            // Stage 1: Resolution-independent RGBA Sobel edge magnitude extraction.
            render_rows_parallel(&mut edge_buf, ctx.abort, |y, out_row| {
                let yi = y as i32;
                for (x, dst_px) in out_row.iter_mut().enumerate() {
                    let xi = x as i32;
                    let sample = |dx: i32, dy: i32| -> Rgba32F {
                        src.get_pixel_clamped(xi.saturating_add(dx), yi.saturating_add(dy))
                            .sanitized()
                    };

                    let tl = sample(-step_px, -step_px);
                    let tc = sample(0, -step_px);
                    let tr = sample(step_px, -step_px);
                    let ml = sample(-step_px, 0);
                    let mc = sample(0, 0);
                    let mr = sample(step_px, 0);
                    let bl = sample(-step_px, step_px);
                    let bc = sample(0, step_px);
                    let br = sample(step_px, step_px);

                    let gx_r = (tr.r + 2.0 * mr.r + br.r) - (tl.r + 2.0 * ml.r + bl.r);
                    let gy_r = (bl.r + 2.0 * bc.r + br.r) - (tl.r + 2.0 * tc.r + tr.r);
                    let gx_g = (tr.g + 2.0 * mr.g + br.g) - (tl.g + 2.0 * ml.g + bl.g);
                    let gy_g = (bl.g + 2.0 * bc.g + br.g) - (tl.g + 2.0 * tc.g + tr.g);
                    let gx_b = (tr.b + 2.0 * mr.b + br.b) - (tl.b + 2.0 * ml.b + bl.b);
                    let gy_b = (bl.b + 2.0 * bc.b + br.b) - (tl.b + 2.0 * tc.b + tr.b);
                    let gx_a = (tr.a + 2.0 * mr.a + br.a) - (tl.a + 2.0 * ml.a + bl.a);
                    let gy_a = (bl.a + 2.0 * bc.a + br.a) - (tl.a + 2.0 * tc.a + tr.a);

                    let mag_r = (gx_r * gx_r + gy_r * gy_r).sqrt();
                    let mag_g = (gx_g * gx_g + gy_g * gy_g).sqrt();
                    let mag_b = (gx_b * gx_b + gy_b * gy_b).sqrt();
                    let mag_a = (gx_a * gx_a + gy_a * gy_a).sqrt();

                    let mag = (0.25 * (mag_r.max(mag_g).max(mag_b).max(mag_a))).min(4.0);
                    let strength = safe_clamp_f32(
                        safe_div_f32(mag - threshold, (1.0 - threshold).max(0.05), 0.0),
                        0.0,
                        2.5,
                    );

                    if strength <= 1e-5 {
                        *dst_px = Rgba32F::new(0.0, 0.0, 0.0, 1.0);
                    } else {
                        let tint_r = col[0] * (1.0 - color_preserve) + mc.r * color_preserve;
                        let tint_g = col[1] * (1.0 - color_preserve) + mc.g * color_preserve;
                        let tint_b = col[2] * (1.0 - color_preserve) + mc.b * color_preserve;
                        *dst_px = Rgba32F::new(
                            (tint_r * strength).max(0.0),
                            (tint_g * strength).max(0.0),
                            (tint_b * strength).max(0.0),
                            1.0,
                        );
                    }
                }
            })?;

            // Stage 2: Optional multi-pass linear Gaussian bloom on extracted edge map.
            let radius_px =
                normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
            if radius_px > 0 {
                let mut scratch = pool.acquire(width, height)?;
                let blur_res = gaussian_approx_blur(
                    &edge_buf,
                    &mut glow_buf,
                    &mut scratch,
                    radius_px,
                    ctx.abort,
                );
                pool.release(scratch);
                blur_res?;
            } else {
                glow_buf.copy_from(&edge_buf)?;
            }

            // Stage 3: Combine crisp edge core + optical halo onto source frame.
            let src_px = src.pixels();
            let edge_px = edge_buf.pixels();
            let glow_px = glow_buf.pixels();
            let w_usize = width as usize;

            render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                let Some(s_row) = src_px.get(start..start + w_usize) else {
                    return;
                };
                let Some(e_row) = edge_px.get(start..start + w_usize) else {
                    return;
                };
                let Some(g_row) = glow_px.get(start..start + w_usize) else {
                    return;
                };

                for (((sp, ep), gp), dst) in s_row
                    .iter()
                    .zip(e_row.iter())
                    .zip(g_row.iter())
                    .zip(out_row.iter_mut())
                {
                    let base = sp.sanitized();
                    let er = (ep.r * 0.45 + gp.r * 0.95) * intensity;
                    let eg = (ep.g * 0.45 + gp.g * 0.95) * intensity;
                    let eb = (ep.b * 0.45 + gp.b * 0.95) * intensity;

                    *dst = match mode {
                        2 => Rgba32F::new(er.max(0.0), eg.max(0.0), eb.max(0.0), 1.0),
                        1 => {
                            let scr = |s: f32, l: f32| {
                                let sc = s.max(0.0);
                                let lc = safe_clamp_f32(l, 0.0, 1.0);
                                sc + lc - sc.min(1.0) * lc
                            };
                            Rgba32F::new(
                                scr(base.r, er),
                                scr(base.g, eg),
                                scr(base.b, eb),
                                safe_clamp_f32(base.a.max((er.max(eg).max(eb)).min(1.0)), 0.0, 1.0),
                            )
                        }
                        _ => Rgba32F::new(
                            (base.r + er).max(0.0),
                            (base.g + eg).max(0.0),
                            (base.b + eb).max(0.0),
                            safe_clamp_f32(base.a.max((er.max(eg).max(eb)).min(1.0)), 0.0, 1.0),
                        ),
                    };
                }
            })
        })();

        pool.release(edge_buf);
        pool.release(glow_buf);
        res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectI};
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
    fn edge_glow_highlights_contrast_boundary_and_expands_rod() {
        let effect = EdgeGlowEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 200.0, 100.0), &params, 0.0);
        assert!(rod.width() > 200.0);

        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("intensity", ParamValue::Double(1.8));
        params.insert("blend_mode", ParamValue::Choice(2)); // Edges Only
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for y in 0..32 {
            for x in 0..32 {
                let px = if x < 16 {
                    Rgba32F::BLACK
                } else {
                    Rgba32F::WHITE
                };
                src.set_pixel(x, y, px);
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

        let on_edge = out.get_pixel(16, 16).expect("edge").b;
        let flat_region = out.get_pixel(2, 16).expect("flat").b;
        assert!(
            on_edge > flat_region * 3.0 + 0.1,
            "edge={on_edge} flat={flat_region}"
        );
    }
}
