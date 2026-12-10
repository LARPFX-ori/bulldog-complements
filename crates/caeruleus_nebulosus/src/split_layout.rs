//! Multi-clip split-screen layout with angled divider, frame border, and independent pan/zoom.

use bulldog_core::{
    AuxClipDescriptor, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Split Layout multi-clip plugin.
pub const SPLIT_LAYOUT_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.split_layout";

const DEFAULT_DIVIDER_COLOR: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-7 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - edge0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sample_transformed(frame: &LinearFrame, u: f32, v: f32, zoom: f32, pan: [f32; 2]) -> Rgba32F {
    let inv_zoom = safe_div_f32(1.0, zoom.max(0.05), 1.0);
    let su = (u - 0.5 - pan[0]) * inv_zoom + 0.5;
    let sv = (v - 0.5 - pan[1]) * inv_zoom + 0.5;
    frame.sample_bilinear(su, sv, false)
}

/// Resolution-independent multi-clip split-screen compositor (`Source` + optional `Secondary`).
#[derive(Debug, Default)]
pub struct SplitLayoutEffect;

impl EffectPlugin for SplitLayoutEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPLIT_LAYOUT_ID.to_owned(),
            label: "Bulldog Split Layout".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Multi-clip split-screen layout with rotatable divider, optional frame border, and independent pan/zoom for both inputs.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::General,
            params: vec![
                ParamDescriptor::double(
                    "split_position",
                    "Split Position",
                    "Normalized divider position across the frame (0 = full B, 0.5 = center, 1 = full A)",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Divider Angle",
                    "Angle of the split normal in degrees (0 = vertical left/right, 90 = horizontal)",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "divider_width",
                    "Divider Width",
                    "Width of the central divider line normalized to frame height",
                    0.006,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "divider_softness",
                    "Divider Softness",
                    "Feather softness of the split seam normalized to frame height",
                    0.002,
                    0.0,
                    0.1,
                ),
                ParamDescriptor::rgba(
                    "divider_color",
                    "Divider & Border Color",
                    "Linear RGBA color of the divider stroke and outer border",
                    DEFAULT_DIVIDER_COLOR,
                ),
                ParamDescriptor::double(
                    "border_width",
                    "Outer Border Width",
                    "Outer frame border thickness normalized to frame height",
                    0.0,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::boolean(
                    "swap_inputs",
                    "Swap Inputs",
                    "Swap Primary (Source) and Secondary sides",
                    false,
                ),
                ParamDescriptor::double(
                    "zoom_a",
                    "Primary Zoom",
                    "Independent scale factor for Primary side",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::point2d(
                    "pan_a",
                    "Primary Pan",
                    "Independent normalized offset for Primary side",
                    [0.0, 0.0],
                    [-1.0, -1.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "zoom_b",
                    "Secondary Zoom",
                    "Independent scale factor for Secondary side",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::point2d(
                    "pan_b",
                    "Secondary Pan",
                    "Independent normalized offset for Secondary side",
                    [0.0, 0.0],
                    [-1.0, -1.0],
                    [1.0, 1.0],
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let split_x = params.get_double("split_position", 0.5, 0.0, 1.0);
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::vertical_line("split_position", "Split Position", 0.5),
                OverlayHandle::angle(
                    "angle_deg",
                    "Divider Angle",
                    None,
                    [split_x, 0.5],
                    0.16,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::VerticalRule {
                x_param: "split_position".to_owned(),
                angle_param: Some("angle_deg".to_owned()),
                color: [1.0, 0.80, 0.22, 0.88],
                dashed: false,
            }],
        ))
    }

    fn aux_clips(&self) -> Vec<AuxClipDescriptor> {
        vec![AuxClipDescriptor::optional("Secondary")]
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let pos = params.get_double("split_position", 0.5, 0.0, 1.0);
        let div_w = params.get_double("divider_width", 0.006, 0.0, 0.08);
        let soft = params.get_double("divider_softness", 0.002, 0.0, 0.1);
        let border = params.get_double("border_width", 0.0, 0.0, 0.08);
        let swap = params.get_bool("swap_inputs", false);
        let zoom_a = params.get_double("zoom_a", 1.0, 0.25, 4.0);
        let pan_a = params.get_point2d("pan_a", [0.0, 0.0], [-1.0, -1.0], [1.0, 1.0]);
        if !swap
            && pos >= 1.0 - 1e-6
            && div_w <= 1e-6
            && soft <= 1e-6
            && border <= 1e-6
            && (zoom_a - 1.0).abs() <= 1e-6
            && pan_a[0].abs() <= 1e-6
            && pan_a[1].abs() <= 1e-6
        {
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
        let Some(src_a) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let src_b = inputs.aux_clip("Secondary");

        let split_pos = params.get_double("split_position", 0.5, 0.0, 1.0) as f32;
        let angle = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let div_w = params.get_double("divider_width", 0.006, 0.0, 0.08) as f32;
        let div_soft = params.get_double("divider_softness", 0.002, 0.0, 0.1) as f32;
        let [dr, dg, db, da] = params.get_rgba("divider_color", DEFAULT_DIVIDER_COLOR);
        let border_w = params.get_double("border_width", 0.0, 0.0, 0.08) as f32;
        let swap = params.get_bool("swap_inputs", false);
        let zoom_a = params.get_double("zoom_a", 1.0, 0.25, 4.0) as f32;
        let pan_a = params.get_point2d("pan_a", [0.0, 0.0], [-1.0, -1.0], [1.0, 1.0]);
        let zoom_b = params.get_double("zoom_b", 1.0, 0.25, 4.0) as f32;
        let pan_b = params.get_point2d("pan_b", [0.0, 0.0], [-1.0, -1.0], [1.0, 1.0]);

        let width = src_a.width();
        let height = src_a.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let aa = inv_h.max(1e-4);

        let (ny, nx) = angle.sin_cos();
        let half_span = 0.5 * (aspect * nx.abs() + ny.abs()).max(1e-4);
        let anchor = (split_pos * 2.0 - 1.0) * half_span;
        let seam_half = (div_soft * 0.5).max(aa);
        let half_div = div_w * 0.5;
        let line_color = Rgba32F::new(dr.max(0.0), dg.max(0.0), db.max(0.0), da);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = v - 0.5;
            let edge_y = v.min(1.0 - v);

            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = (u - 0.5) * aspect;
                let signed_d = (px * nx + py * ny) - anchor;

                let mix_b_raw = smoothstep(-seam_half, seam_half, signed_d);
                let mix_b = if swap { 1.0 - mix_b_raw } else { mix_b_raw };

                let px_a = if mix_b < 1.0 - 1e-6 {
                    sample_transformed(src_a, u, v, zoom_a, pan_a)
                } else {
                    Rgba32F::TRANSPARENT
                };
                let px_b = if mix_b > 1e-6 {
                    if let Some(sec) = src_b {
                        sample_transformed(sec, u, v, zoom_b, pan_b)
                    } else {
                        Rgba32F::TRANSPARENT
                    }
                } else {
                    Rgba32F::TRANSPARENT
                };

                let base = if mix_b <= 1e-6 {
                    px_a
                } else if mix_b >= 1.0 - 1e-6 {
                    px_b
                } else {
                    px_a.premultiply()
                        .lerp(px_b.premultiply(), mix_b)
                        .unpremultiply()
                };

                let div_cov = if half_div > 1e-6 {
                    smoothstep(half_div + aa, (half_div - aa).max(0.0), signed_d.abs())
                } else {
                    0.0
                };
                let border_cov = if border_w > 1e-6 {
                    let edge_x = u.min(1.0 - u) * aspect;
                    let edge_d = edge_x.min(edge_y);
                    smoothstep(border_w + aa, (border_w - aa).max(0.0), edge_d)
                } else {
                    0.0
                };

                let stroke_cov = div_cov.max(border_cov);
                if stroke_cov > 1e-6 && line_color.a > 1e-6 {
                    let fg = Rgba32F::new(
                        line_color.r,
                        line_color.g,
                        line_color.b,
                        safe_clamp_f32(stroke_cov * line_color.a, 0.0, 1.0),
                    );
                    *o = fg.over(base);
                } else {
                    *o = base;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        AuxFrame, BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn split_layout_composites_two_clips_with_divider_and_swap() {
        let effect = SplitLayoutEffect;
        let mut pool = BufferPool::new();
        let mut a = pool.acquire(32, 32).unwrap();
        let mut b = pool.acquire(32, 32).unwrap();
        a.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        b.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 1.0, 1.0));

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
            name: "Secondary",
            frame: &b,
        }];
        let inputs = RenderInputs {
            source: Some(&a),
            aux: &aux,
            ..Default::default()
        };
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("divider_width", ParamValue::Double(0.08));
        params.insert("divider_softness", ParamValue::Double(0.0));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let left = out.get_pixel(4, 8).unwrap();
        let mid = out.get_pixel(16, 8).unwrap();
        let right = out.get_pixel(28, 8).unwrap();
        assert!(left.r > 0.9 && left.b < 0.2, "left={left:?}");
        assert!(mid.r > 0.8 && mid.g > 0.8 && mid.b > 0.8, "divider={mid:?}");
        assert!(right.b > 0.9 && right.r < 0.2, "right={right:?}");

        // Swapping flips A and B cleanly.
        params.insert("swap_inputs", ParamValue::Bool(true));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(4, 8).unwrap().b > 0.9);
        assert!(out.get_pixel(28, 8).unwrap().r > 0.9);
    }
}
