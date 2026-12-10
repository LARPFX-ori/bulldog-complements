//! **Bulldog Gradient Ramp** — Linear, radial, and 4-corner color gradient generator/overlay.
//!
//! Computes smooth linear-light gradients with deterministic Interleaved Gradient Noise
//! anti-banding dithering and Normal / Multiply / Screen / Add / Overlay blend modes.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, hash_2d_signed, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Gradient Ramp utility.
pub const GRADIENT_RAMP_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.gradient_ramp";

const RAMP_SHAPES: [&str; 3] = ["Linear", "Radial", "Four-Corner"];
const BLEND_MODES: [&str; 5] = [
    "Normal Over",
    "Multiply",
    "Screen",
    "Add (Linear)",
    "Overlay",
];

/// Multi-mode linear-light gradient ramp generator and overlay.
#[derive(Debug, Default)]
pub struct GradientRampEffect;

impl EffectPlugin for GradientRampEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: GRADIENT_RAMP_ID.to_owned(),
            label: "Bulldog Gradient Ramp".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Linear, radial, and four-corner color gradient generator and ND/gel overlay with anti-banding dithering."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "shape",
                    "Gradient Shape",
                    "Linear ramp, radial gradient, or 4-corner bilinear color field",
                    0,
                    &RAMP_SHAPES,
                ),
                ParamDescriptor::point2d(
                    "start_point",
                    "Start / Center",
                    "Normalized start point (Linear) or center (Radial)",
                    [0.5, 0.9],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "end_point",
                    "End / Outer Edge",
                    "Normalized end point (Linear) or outer radius reference (Radial)",
                    [0.5, 0.1],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::rgba(
                    "color_start",
                    "Start / Top-Left Color",
                    "Primary start color (or top-left in Four-Corner mode)",
                    [0.08, 0.22, 0.48, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_end",
                    "End / Bottom-Right Color",
                    "Primary end color (or bottom-right in Four-Corner mode)",
                    [0.85, 0.36, 0.14, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_tr",
                    "Top-Right Color",
                    "Top-right corner color used in Four-Corner mode",
                    [0.12, 0.65, 0.72, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_bl",
                    "Bottom-Left Color",
                    "Bottom-left corner color used in Four-Corner mode",
                    [0.18, 0.08, 0.32, 1.0],
                ),
                ParamDescriptor::double(
                    "smoothness",
                    "Midpoint Smoothness",
                    "Blends between linear ramp (0.0) and smooth S-curve easing (1.0)",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "dither",
                    "Anti-Banding Dither",
                    "Subtle deterministic triangular dither eliminating 8-bit gradient banding",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How the gradient composites over the source image",
                    0,
                    &BLEND_MODES,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the gradient layer (0.0 = bypass)",
                    0.65,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let shape = params.get_choice("shape", 0, RAMP_SHAPES.len());
        let mut spec = OverlaySpec::segment(
            OverlayHandle::new("start_point", "Start / Center")
                .with_shape(HandleShape::Circle)
                .with_color([0.25, 0.85, 1.0, 1.0]),
            OverlayHandle::new("end_point", "End / Edge")
                .with_shape(HandleShape::Diamond)
                .with_color([1.0, 0.65, 0.22, 1.0]),
            [0.95, 0.95, 1.0, 0.85],
            true,
        )
        .with_group_move("Move Gradient");
        if shape == 1 {
            spec = spec.with_guide(OverlayGuide::RadialRingBetween {
                center_handle: 0,
                edge_handle: 1,
                color: [1.0, 0.72, 0.25, 0.75],
                dashed: true,
            });
        }
        Some(spec)
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0);
        if opacity <= 1e-6 {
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
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let shape = params.get_choice("shape", 0, RAMP_SHAPES.len());
        let p0 = params.get_point2d("start_point", [0.5, 0.9], [-0.5, -0.5], [1.5, 1.5]);
        let p1 = params.get_point2d("end_point", [0.5, 0.1], [-0.5, -0.5], [1.5, 1.5]);
        let c0 = params.get_rgba("color_start", [0.08, 0.22, 0.48, 1.0]);
        let c1 = params.get_rgba("color_end", [0.85, 0.36, 0.14, 1.0]);
        let ctr = params.get_rgba("color_tr", [0.12, 0.65, 0.72, 1.0]);
        let cbl = params.get_rgba("color_bl", [0.18, 0.08, 0.32, 1.0]);
        let smoothness = params.get_double("smoothness", 0.35, 0.0, 1.0) as f32;
        let dither = params.get_double("dither", 0.5, 0.0, 1.0) as f32;
        let blend_mode = params.get_choice("blend_mode", 0, BLEND_MODES.len());

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        let ax = (p1[0] - p0[0]) * aspect;
        let ay = p1[1] - p0[1];
        let axis_len2 = (ax * ax + ay * ay).max(1e-6);
        let axis_len = axis_len2.sqrt();

        let col0 = Rgba32F::new(c0[0], c0[1], c0[2], c0[3]);
        let col1 = Rgba32F::new(c1[0], c1[1], c1[2], c1[3]);
        let col_tr = Rgba32F::new(ctr[0], ctr[1], ctr[2], ctr[3]);
        let col_bl = Rgba32F::new(cbl[0], cbl[1], cbl[2], cbl[3]);

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                let grad = if shape == 2 {
                    // Four-corner bilinear interpolation (canonical Y-up: v=1 top, v=0 bottom).
                    let top = col0.lerp(col_tr, u);
                    let bot = col_bl.lerp(col1, u);
                    bot.lerp(top, v)
                } else {
                    let dx = (u - p0[0]) * aspect;
                    let dy = v - p0[1];
                    let raw_t = if shape == 1 {
                        safe_clamp_f32((dx * dx + dy * dy).sqrt() / axis_len, 0.0, 1.0)
                    } else {
                        safe_clamp_f32((dx * ax + dy * ay) / axis_len2, 0.0, 1.0)
                    };
                    let smooth_t = raw_t * raw_t * (3.0 - 2.0 * raw_t);
                    let t = raw_t + (smooth_t - raw_t) * smoothness;
                    col0.lerp(col1, t)
                };

                let dith = if dither > 1e-4 {
                    hash_2d_signed(x as i32, y as i32, 0, 7919) * (dither / 255.0)
                } else {
                    0.0
                };

                let gr = (grad.r + dith).max(0.0);
                let gg = (grad.g + dith).max(0.0);
                let gb = (grad.b + dith).max(0.0);
                let eff_a = safe_clamp_f32(grad.a * opacity, 0.0, 1.0);

                let blended = match blend_mode {
                    1 => Rgba32F::new(base.r * gr, base.g * gg, base.b * gb, base.a),
                    2 => {
                        let scr = |s: f32, g: f32| {
                            let sc = s.max(0.0);
                            let gc = safe_clamp_f32(g, 0.0, 1.0);
                            sc + gc - sc.min(1.0) * gc
                        };
                        Rgba32F::new(scr(base.r, gr), scr(base.g, gg), scr(base.b, gb), base.a)
                    }
                    3 => Rgba32F::new(base.r + gr, base.g + gg, base.b + gb, base.a),
                    4 => {
                        let ov = |s: f32, g: f32| {
                            let sc = safe_clamp_f32(s, 0.0, 1.0);
                            let gc = safe_clamp_f32(g, 0.0, 1.0);
                            if sc < 0.5 {
                                2.0 * sc * gc
                            } else {
                                1.0 - 2.0 * (1.0 - sc) * (1.0 - gc)
                            }
                        };
                        Rgba32F::new(ov(base.r, gr), ov(base.g, gg), ov(base.b, gb), base.a)
                    }
                    _ => Rgba32F::new(gr, gg, gb, 1.0),
                };

                *dst = if blend_mode == 0 {
                    Rgba32F::new(gr, gg, gb, eff_a).over(base)
                } else {
                    base.lerp(blended, eff_a)
                };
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
    fn gradient_ramp_interpolates_and_respects_identity() {
        let effect = GradientRampEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("opacity", ParamValue::Double(1.0));
        params.insert("dither", ParamValue::Double(0.0));
        let mut src = LinearFrame::try_new(16, 16).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        let mut out = LinearFrame::try_new(16, 16).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &params,
                &test_ctx(16, 16),
                &mut pool,
            )
            .expect("render");

        let top = out.get_pixel(8, 15).expect("top");
        let bot = out.get_pixel(8, 0).expect("bot");
        assert!(top.b > top.r && bot.r > bot.b, "top={top:?} bot={bot:?}");
    }
}
