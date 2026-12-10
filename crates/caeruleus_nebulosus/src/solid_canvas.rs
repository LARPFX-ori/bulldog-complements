//! **Bulldog Solid Canvas** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! producing solid mattes, 2-color linear/radial gradients, transparency checkerboards, and
//! studio vignette backdrops with deterministic anti-banding dithering.

use bulldog_core::{
    BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Solid Canvas media generator.
pub const SOLID_CANVAS_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.solid_canvas";

const CANVAS_MODES: [&str; 5] = [
    "Solid Color",
    "Linear Gradient",
    "Radial Gradient",
    "Checkerboard",
    "Studio Vignette",
];

/// Zero-input procedural color matte, gradient, and backdrop Media Generator.
#[derive(Debug, Default)]
pub struct SolidCanvasGenerator;

impl EffectPlugin for SolidCanvasGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SOLID_CANVAS_ID.to_owned(),
            label: "Bulldog Solid Canvas".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input media generator producing solid color mattes, anti-banded linear/radial gradients, checkerboards, and studio vignette backdrops."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Canvas Style",
                    "Procedural background pattern generated",
                    1,
                    &CANVAS_MODES,
                ),
                ParamDescriptor::rgba(
                    "color_a",
                    "Primary Color",
                    "Main solid color, gradient start/center color, or bright checker tile",
                    [0.09, 0.16, 0.30, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_b",
                    "Secondary Color",
                    "Gradient end/edge color, vignette perimeter, or dark checker tile",
                    [0.02, 0.03, 0.06, 1.0],
                ),
                ParamDescriptor::point2d(
                    "start_point",
                    "Start / Center",
                    "Normalized start point (Linear) or center (Radial / Studio Vignette)",
                    [0.5, 0.85],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "end_point",
                    "End / Outer Edge",
                    "Normalized end point (Linear) or outer radius reference (Radial)",
                    [0.5, 0.15],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "checker_size",
                    "Checker Cell Size",
                    "Tile size normalized to frame height for Checkerboard mode",
                    0.06,
                    0.008,
                    0.35,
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
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Output alpha multiplier (0.0 = fully transparent)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::segment(
            OverlayHandle::new("start_point", "Start / Center")
                .with_shape(HandleShape::Circle)
                .with_color([0.20, 0.88, 1.0, 1.0]),
            OverlayHandle::new("end_point", "End / Edge")
                .with_shape(HandleShape::Diamond)
                .with_color([1.0, 0.72, 0.22, 1.0]),
            [0.85, 0.90, 1.0, 0.78],
            true,
        ))
    }

    fn render(
        &self,
        _inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let width = ctx.bounds.width();
        let height = ctx.bounds.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let mode = params.get_choice("mode", 1, CANVAS_MODES.len());
        let ca = params.get_rgba("color_a", [0.09, 0.16, 0.30, 1.0]);
        let cb = params.get_rgba("color_b", [0.02, 0.03, 0.06, 1.0]);
        let start = params.get_point2d("start_point", [0.5, 0.85], [-0.5, -0.5], [1.5, 1.5]);
        let end = params.get_point2d("end_point", [0.5, 0.15], [-0.5, -0.5], [1.5, 1.5]);
        let cell_norm = params.get_double("checker_size", 0.06, 0.008, 0.35) as f32;
        let smoothness = params.get_double("smoothness", 0.35, 0.0, 1.0) as f32;
        let dither = params.get_double("dither", 0.45, 0.0, 1.0) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        let dx = (end[0] - start[0]) * aspect;
        let dy = end[1] - start[1];
        let seg_len_sq = (dx * dx + dy * dy).max(1e-6);
        let seg_len = seg_len_sq.sqrt();
        let cell_px = (cell_norm * height as f32).max(2.0);
        let inv_cell = safe_div_f32(1.0, cell_px, 0.1);

        render_rows_parallel(output, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, px) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let mut t = match mode {
                    0 => 0.0,
                    1 => {
                        let rx = (u - start[0]) * aspect;
                        let ry = v - start[1];
                        safe_clamp_f32((rx * dx + ry * dy) / seg_len_sq, 0.0, 1.0)
                    }
                    2 => {
                        let rx = (u - start[0]) * aspect;
                        let ry = v - start[1];
                        safe_clamp_f32(rx.hypot(ry) / seg_len, 0.0, 1.0)
                    }
                    3 => {
                        let cx = ((x as f32) * inv_cell).floor() as i64;
                        let cy = ((y as f32) * inv_cell).floor() as i64;
                        if ((cx + cy) & 1) == 0 { 0.0 } else { 1.0 }
                    }
                    _ => {
                        let rx = (u - start[0]) * aspect;
                        let ry = v - start[1];
                        let max_r = (0.5 * aspect).hypot(0.5).max(0.25);
                        let r = safe_clamp_f32(rx.hypot(ry) / max_r, 0.0, 1.0);
                        r * r
                    }
                };

                if mode == 1 || mode == 2 || mode == 4 {
                    let smooth_t = t * t * (3.0 - 2.0 * t);
                    t = t + (smooth_t - t) * smoothness;
                }

                let dith = if dither > 1e-6 && mode != 0 && mode != 3 {
                    let n1 = hash_2d_signed(x as i32, y as i32, 0, 107);
                    let n2 = hash_2d_signed(x as i32, y as i32, 1, 313);
                    (n1 + n2) * (0.5 / 255.0) * dither
                } else {
                    0.0
                };

                let r = (ca[0] + (cb[0] - ca[0]) * t + dith).max(0.0);
                let g = (ca[1] + (cb[1] - ca[1]) * t + dith).max(0.0);
                let b = (ca[2] + (cb[2] - ca[2]) * t + dith).max(0.0);
                let a = safe_clamp_f32((ca[3] + (cb[3] - ca[3]) * t) * opacity, 0.0, 1.0);

                *px = Rgba32F::new(r, g, b, a);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    #[test]
    fn solid_canvas_renders_all_modes_without_source_clip() {
        let plugin = SolidCanvasGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);
        assert!(plugin.supports_generator_context());

        let mut pool = BufferPool::new();
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 36),
            rod: RectD::new(0.0, 0.0, 64.0, 36.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        for mode in 0..CANVAS_MODES.len() {
            let mut params = ParamSet::defaults_from(&desc.params);
            params.insert("mode", ParamValue::Choice(mode));
            let mut out = LinearFrame::try_new(1, 1).expect("frame");
            plugin
                .render(
                    &RenderInputs::generator(),
                    &mut out,
                    &params,
                    &ctx,
                    &mut pool,
                )
                .expect("generator render must succeed");
            assert_eq!(out.width(), 64);
            assert_eq!(out.height(), 36);
            assert!(out.pixels().iter().all(|p| p.r.is_finite() && p.a > 0.9));
        }
    }
}
