//! **Bulldog Light Sweep** — Directional specular light beam sweeping across image or alpha.
//!
//! Renders a crisp-to-soft linear specular light band at any angle and sweep position,
//! with optional Sobel bevel edge glint and alpha masking for logos and titles.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Light Sweep effect.
pub const LIGHT_SWEEP_ID: &str = "br.com.bulldog.complements.sapphirus.light_sweep";

/// Directional linear specular light sweep effect.
#[derive(Debug, Default)]
pub struct LightSweepEffect;

impl EffectPlugin for LightSweepEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LIGHT_SWEEP_ID.to_owned(),
            label: "Bulldog Light Sweep".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Directional specular light beam sweeping across footage or alpha cutouts with edge bevel glint in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Sweep Center",
                    "Normalized anchor position of the light beam center",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Beam Angle",
                    "Orientation angle of the light beam in degrees",
                    -32.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "width",
                    "Beam Width",
                    "Normalized half-width of the specular sweep band",
                    0.12,
                    0.005,
                    0.6,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Sweep Intensity",
                    "Linear HDR emission gain of the main light beam",
                    1.1,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "edge_glint",
                    "Edge Bevel Glint",
                    "Extra specular reflection along high-contrast edges and alpha rims inside the beam",
                    0.65,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "falloff_sharpness",
                    "Beam Sharpness",
                    "Controls how sharply the beam core concentrates relative to its soft halo",
                    1.8,
                    0.4,
                    5.0,
                ),
                ParamDescriptor::rgba(
                    "light_color",
                    "Light Color",
                    "Linear RGBA tint of the sweeping beam",
                    [1.0, 0.95, 0.85, 1.0],
                ),
                ParamDescriptor::boolean(
                    "mask_by_alpha",
                    "Clip To Source Alpha",
                    "Restricts the specular sweep strictly to opaque pixels of the source layer",
                    true,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Sweep Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([1.0, 0.90, 0.35, 1.0]),
                OverlayHandle::angle(
                    "angle_deg",
                    "Beam Angle",
                    Some("center"),
                    [0.5, 0.5],
                    0.20,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
                OverlayHandle::radius("width", "Beam Width", Some("center"), [0.5, 0.5], 90.0, 1.0)
                    .with_color([1.0, 0.72, 0.20, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::SpanLine {
                anchor_handle: Some(0),
                anchor_fallback: [0.5, 0.5],
                angle_param: Some("angle_deg".to_owned()),
                angle_offset_deg: 0.0,
                half_length: 0.42,
                color: [1.0, 0.92, 0.45, 0.80],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.1, 0.0, 5.0);
        let glint = params.get_double("edge_glint", 0.65, 0.0, 3.0);
        if intensity <= 1e-6 && glint <= 1e-6 {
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
        let intensity = params.get_double("intensity", 1.1, 0.0, 5.0) as f32;
        let edge_glint = params.get_double("edge_glint", 0.65, 0.0, 3.0) as f32;
        if intensity <= 1e-6 && edge_glint <= 1e-6 {
            return output.copy_from(src);
        }

        let center = params.get_point2d("center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let angle_rad = (params.get_double("angle_deg", -32.0, -180.0, 180.0) as f32).to_radians();
        let beam_w = params.get_double("width", 0.12, 0.005, 0.6) as f32;
        let sharpness = params.get_double("falloff_sharpness", 1.8, 0.4, 5.0) as f32;
        let col = params.get_rgba("light_color", [1.0, 0.95, 0.85, 1.0]);
        let mask_alpha = params.get_bool("mask_by_alpha", true);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let (sin_a, cos_a) = angle_rad.sin_cos();
        let cx = center[0];
        let cy = center[1];
        let inv_bw = safe_div_f32(1.0, beam_w.max(0.002), 10.0);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let yi = y as i32;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = src_px.sanitized();

                let alpha_mask = if mask_alpha { base.a } else { 1.0 };
                if alpha_mask <= 1e-6 {
                    *dst_px = base;
                    continue;
                }

                // Perpendicular signed distance from the oriented light-beam axis.
                let dx = (u - cx) * aspect;
                let dy = v - cy;
                let perp = (dx * cos_a + dy * sin_a).abs();
                let norm_d = perp * inv_bw;
                if norm_d > 3.5 {
                    *dst_px = base;
                    continue;
                }

                let beam_env = (-norm_d.powf(sharpness) * 1.8).exp();
                let mut total_emit = beam_env * intensity;

                if edge_glint > 1e-4 && beam_env > 1e-3 {
                    let xi = x as i32;
                    let l_left = src.get_pixel_clamped(xi - 1, yi).sanitized();
                    let l_right = src.get_pixel_clamped(xi + 1, yi).sanitized();
                    let l_up = src.get_pixel_clamped(xi, yi - 1).sanitized();
                    let l_down = src.get_pixel_clamped(xi, yi + 1).sanitized();
                    let gx = (l_right.luma_rec709() - l_left.luma_rec709()).abs()
                        + (l_right.a - l_left.a).abs();
                    let gy = (l_down.luma_rec709() - l_up.luma_rec709()).abs()
                        + (l_down.a - l_up.a).abs();
                    let edge_mag = (gx * gx + gy * gy).sqrt().min(2.0);
                    total_emit += edge_mag * beam_env * edge_glint * 1.4;
                }

                let gain = total_emit * alpha_mask;
                let out_a = if mask_alpha {
                    base.a
                } else {
                    safe_clamp_f32(base.a.max((gain * 0.5).min(1.0)), 0.0, 1.0)
                };
                *dst_px = Rgba32F::new(
                    (base.r + gain * col[0]).max(0.0),
                    (base.g + gain * col[1]).max(0.0),
                    (base.b + gain * col[2]).max(0.0),
                    out_a,
                );
            }
        })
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
    fn light_sweep_brightens_beam_center_and_respects_alpha_mask() {
        let effect = LightSweepEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(0.0));
        params.insert("edge_glint", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("intensity", ParamValue::Double(1.5));
        params.insert("angle_deg", ParamValue::Double(0.0));
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for y in 0..32 {
            for x in 0..32 {
                let a = if y == 0 { 0.0 } else { 1.0 };
                src.set_pixel(x, y, Rgba32F::new(0.1, 0.1, 0.1, a));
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

        assert_eq!(out.get_pixel(16, 0).expect("trans").a, 0.0);
        let center_r = out.get_pixel(16, 16).expect("center").r;
        let far_r = out.get_pixel(1, 16).expect("far").r;
        assert!(center_r > far_r + 0.5, "center={center_r} far={far_r}");
    }
}
