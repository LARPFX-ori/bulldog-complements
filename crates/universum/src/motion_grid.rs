//! **Bulldog Motion Grid** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! rendering an analytical 3D perspective infinite scrolling neon/tech floor grid with luminous
//! horizon glow, sky gradient, and optional retro sun disc.

use bulldog_core::{
    BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
    OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Motion Grid media generator.
pub const MOTION_GRID_ID: &str = "br.com.bulldog.complements.universum.motion_grid";

/// Zero-input 3D perspective scrolling neon grid and horizon backdrop Media Generator.
#[derive(Debug, Default)]
pub struct MotionGridGenerator;

impl EffectPlugin for MotionGridGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MOTION_GRID_ID.to_owned(),
            label: "Bulldog Motion Grid".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input 3D perspective scrolling neon floor grid with luminous horizon fog, sky gradient, and optional segmented horizon sun."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::double(
                    "horizon_y",
                    "Horizon Height",
                    "Normalized vertical position of the horizon line (0 = bottom, 1 = top)",
                    0.48,
                    0.15,
                    0.85,
                ),
                ParamDescriptor::double(
                    "grid_density",
                    "Grid Density",
                    "Spatial spacing frequency of the 3D perspective floor grid",
                    6.0,
                    1.5,
                    24.0,
                ),
                ParamDescriptor::double(
                    "scroll_speed",
                    "Forward Scroll Speed",
                    "Deterministic forward travel speed along the Z axis",
                    1.8,
                    -8.0,
                    8.0,
                ),
                ParamDescriptor::double(
                    "line_width",
                    "Grid Line Width",
                    "Normalized stroke thickness of grid lines",
                    0.045,
                    0.01,
                    0.18,
                ),
                ParamDescriptor::double(
                    "glow_intensity",
                    "Neon Glow",
                    "Linear HDR emission intensity of the perspective grid and horizon band",
                    1.35,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::boolean(
                    "show_sun",
                    "Horizon Sun Disc",
                    "Draws a retro segmented glowing sun disc above the horizon",
                    true,
                ),
                ParamDescriptor::rgba(
                    "grid_color",
                    "Grid Neon Color",
                    "Linear RGBA color of the glowing floor grid lines",
                    [0.12, 0.82, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "horizon_color",
                    "Horizon Glow Color",
                    "Linear RGBA atmospheric glow color along the horizon",
                    [0.92, 0.22, 0.58, 1.0],
                ),
                ParamDescriptor::rgba(
                    "sky_color",
                    "Zenith Sky Color",
                    "Linear RGBA deep background color at top and near floor",
                    [0.015, 0.012, 0.045, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Output alpha multiplier",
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
                OverlayHandle::horizontal_line("horizon_y", "Horizon Height", 0.5)
                    .with_color([0.95, 0.28, 0.62, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::HorizontalRule {
                y_param: "horizon_y".to_owned(),
                color: [0.95, 0.28, 0.62, 0.85],
                dashed: true,
            }],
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

        let horizon_y = params.get_double("horizon_y", 0.48, 0.15, 0.85) as f32;
        let density = params.get_double("grid_density", 6.0, 1.5, 24.0) as f32;
        let speed = params.get_double("scroll_speed", 1.8, -8.0, 8.0) as f32;
        let line_w = params.get_double("line_width", 0.045, 0.01, 0.18) as f32;
        let glow = params.get_double("glow_intensity", 1.35, 0.0, 4.0) as f32;
        let show_sun = params.get_bool("show_sun", true);
        let grid_col = params.get_rgba("grid_color", [0.12, 0.82, 1.0, 1.0]);
        let hor_col = params.get_rgba("horizon_color", [0.92, 0.22, 0.58, 1.0]);
        let sky_col = params.get_rgba("sky_color", [0.015, 0.012, 0.045, 1.0]);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let t = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let z_offset = t * speed;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dy = v - horizon_y;
            let horizon_glow = (-dy.abs() * 11.0).exp() * 0.65 * glow;

            for (x, px) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let sx = (u - 0.5) * aspect;

                let mut r = sky_col[0] + hor_col[0] * horizon_glow;
                let mut g = sky_col[1] + hor_col[1] * horizon_glow;
                let mut b = sky_col[2] + hor_col[2] * horizon_glow;

                if dy >= 0.0 {
                    // Upper sky gradient + optional segmented horizon sun.
                    let sky_t = safe_clamp_f32(dy / (1.0 - horizon_y).max(0.05), 0.0, 1.0);
                    let band = (1.0 - sky_t).powf(2.4) * 0.35;
                    r += hor_col[0] * band;
                    g += hor_col[1] * band;
                    b += hor_col[2] * band;

                    if show_sun {
                        let sun_cy = horizon_y + 0.14;
                        let sun_r = 0.22;
                        let d_sun = sx.hypot(v - sun_cy);
                        let sun_edge = safe_clamp_f32((sun_r - d_sun) / (2.0 * inv_h), 0.0, 1.0);
                        if sun_edge > 1e-4 {
                            let sun_grad =
                                safe_clamp_f32((v - (sun_cy - sun_r)) / (2.0 * sun_r), 0.0, 1.0);
                            // Horizontal retro scanline cutouts in lower half of the sun.
                            let stripe_mask = if sun_grad < 0.55 {
                                let wave = (v * 64.0).fract();
                                let cut = 0.12 + (0.55 - sun_grad) * 0.55;
                                if wave < cut { 0.0 } else { 1.0 }
                            } else {
                                1.0
                            };
                            let m = sun_edge * stripe_mask;
                            let sr = 1.0;
                            let sg = 0.22 + 0.72 * sun_grad;
                            let sb = 0.45 * (1.0 - sun_grad) + 0.10 * sun_grad;
                            r = r * (1.0 - m) + sr * m * glow.max(0.4);
                            g = g * (1.0 - m) + sg * m * glow.max(0.4);
                            b = b * (1.0 - m) + sb * m * glow.max(0.4);
                        }
                    }
                } else {
                    // Perspective ground plane projection (z = 1 / |dy|).
                    let depth = (-dy).max(0.004);
                    let z = 0.45 / depth;
                    let gx = sx * z * density;
                    let gz = z * density + z_offset;

                    let fx = (gx.fract() + 1.0).fract();
                    let fz = (gz.fract() + 1.0).fract();
                    let dx_line = fx.min(1.0 - fx);
                    let dz_line = fz.min(1.0 - fz);

                    // Distance-attenuated crisp line + soft halo to prevent horizon aliasing.
                    let dist_fade = safe_clamp_f32(depth * 5.0, 0.0, 1.0);
                    let lw = line_w * (1.0 + z * 0.04);
                    let core_x = safe_clamp_f32(1.0 - dx_line / lw, 0.0, 1.0);
                    let core_z = safe_clamp_f32(1.0 - dz_line / lw, 0.0, 1.0);
                    let core = core_x.max(core_z);
                    let halo = ((-dx_line / (lw * 3.2)).exp() + (-dz_line / (lw * 3.2)).exp())
                        .min(1.0)
                        * 0.35;

                    let emit = (core + halo) * dist_fade * glow;
                    r += grid_col[0] * emit;
                    g += grid_col[1] * emit;
                    b += grid_col[2] * emit;
                }

                *px = Rgba32F::new(
                    r.max(0.0),
                    g.max(0.0),
                    b.max(0.0),
                    safe_clamp_f32(opacity, 0.0, 1.0),
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, PreMultiplication, RectD, RectI};

    #[test]
    fn motion_grid_scrolls_deterministically_across_frames() {
        let plugin = MotionGridGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);
        let params = ParamSet::defaults_from(&desc.params);
        let mut pool = BufferPool::new();
        let make_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 36),
            rod: RectD::new(0.0, 0.0, 64.0, 36.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut f0 = LinearFrame::try_new(1, 1).expect("frame");
        let mut f12 = LinearFrame::try_new(1, 1).expect("frame");
        plugin
            .render(
                &RenderInputs::generator(),
                &mut f0,
                &params,
                &make_ctx(0.0),
                &mut pool,
            )
            .expect("frame 0");
        plugin
            .render(
                &RenderInputs::generator(),
                &mut f12,
                &params,
                &make_ctx(12.0),
                &mut pool,
            )
            .expect("frame 12");
        assert_ne!(f0.pixels(), f12.pixels());
        assert!(f0.pixels().iter().all(|p| p.r.is_finite() && p.a > 0.99));
    }
}
