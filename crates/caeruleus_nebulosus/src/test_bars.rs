//! **Bulldog Test Bars** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! synthesizing clean-room broadcast color bars, PLUGE reference strips, grayscale step wedges,
//! and resolution alignment calibration grids in linear Rec.709 light.

use bulldog_core::{
    BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, render_rows_parallel,
    safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Caeruleus Nebulosus Broadcast Test Bars media generator.
pub const TEST_BARS_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.test_bars";

const PATTERN_MODES: [&str; 4] = [
    "Broadcast Bars (75% + PLUGE)",
    "Full Color Bars (100%)",
    "Grayscale Ramp & Steps",
    "Calibration Grid & Circle",
];

// Standard sRGB/Rec.709 7-bar order: White, Yellow, Cyan, Green, Magenta, Red, Blue.
const MAIN_BARS_SRGB: [[f32; 3]; 7] = [
    [1.0, 1.0, 1.0],
    [1.0, 1.0, 0.0],
    [0.0, 1.0, 1.0],
    [0.0, 1.0, 0.0],
    [1.0, 0.0, 1.0],
    [1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0],
];

// Castellations row (inverted chroma reference): Blue, Black, Magenta, Black, Cyan, Black, White.
const CASTELLATION_SRGB: [[f32; 3]; 7] = [
    [0.0, 0.0, 1.0],
    [0.0, 0.0, 0.0],
    [1.0, 0.0, 1.0],
    [0.0, 0.0, 0.0],
    [0.0, 1.0, 1.0],
    [0.0, 0.0, 0.0],
    [1.0, 1.0, 1.0],
];

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    let x = safe_clamp_f32(c, 0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_rgb(rgb_srgb: [f32; 3], scale: f32, alpha: f32) -> Rgba32F {
    Rgba32F::new(
        srgb_to_linear(rgb_srgb[0] * scale),
        srgb_to_linear(rgb_srgb[1] * scale),
        srgb_to_linear(rgb_srgb[2] * scale),
        alpha,
    )
}

/// Zero-input broadcast color bars, step wedge, and framing calibration Media Generator.
#[derive(Debug, Default)]
pub struct TestBarsGenerator;

impl EffectPlugin for TestBarsGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TEST_BARS_ID.to_owned(),
            label: "Bulldog Test Bars".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input broadcast calibration generator producing 75%/100% color bars with PLUGE, grayscale step wedges, alignment grids, and animated playback indicator."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::choice(
                    "pattern",
                    "Test Pattern",
                    "Broadcast color bars, grayscale ramp, or geometric framing calibration chart",
                    0,
                    &PATTERN_MODES,
                ),
                ParamDescriptor::boolean(
                    "show_sweep",
                    "Animated Playback Marker",
                    "Adds a deterministic moving vertical marker along the bottom strip to confirm live playback",
                    true,
                ),
                ParamDescriptor::double(
                    "sweep_speed",
                    "Marker Speed",
                    "Horizontal travel cycles per 100 frames for the playback marker",
                    1.0,
                    0.1,
                    8.0,
                ),
                ParamDescriptor::double(
                    "grid_density",
                    "Grid Divisions",
                    "Number of vertical grid cells in Calibration Grid mode",
                    12.0,
                    4.0,
                    32.0,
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

        let pattern = params.get_choice("pattern", 0, PATTERN_MODES.len());
        let show_sweep = params.get_bool("show_sweep", true);
        let sweep_speed = params.get_double("sweep_speed", 1.0, 0.1, 8.0) as f32;
        let grid_divs = params.get_double("grid_density", 12.0, 4.0, 32.0) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let t = sanitize_f64(ctx.frame_time, 0.0) as f32;
        let sweep_u = (t * 0.01 * sweep_speed).rem_euclid(1.0);

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, row| {
            // Canonical Y-up normalized V: 0 = bottom, 1 = top.
            let v = (y as f32 + 0.5) * inv_h;
            for (x, px) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let mut col = match pattern {
                    0 => eval_smpte_75(u, v, opacity),
                    1 => {
                        let idx = ((u * 7.0).floor() as usize).min(6);
                        let rgb = MAIN_BARS_SRGB.get(idx).copied().unwrap_or([0.0, 0.0, 0.0]);
                        linear_rgb(rgb, 1.0, opacity)
                    }
                    2 => eval_grayscale_chart(u, v, opacity),
                    _ => eval_calibration_grid(u, v, aspect, grid_divs, opacity),
                };

                if show_sweep && v < 0.035 {
                    let dist = (u - sweep_u).abs();
                    if dist < 0.012 {
                        let k = 1.0 - dist / 0.012;
                        col = Rgba32F::new(
                            col.r + (1.0 - col.r) * k,
                            col.g + (0.78 - col.g) * k,
                            col.b + (0.15 - col.b) * k,
                            opacity,
                        );
                    }
                }

                *px = col;
            }
        })
    }
}

fn eval_smpte_75(u: f32, v: f32, opacity: f32) -> Rgba32F {
    if v >= 0.33 {
        // Upper 2/3: 75% standard Rec.709 color bars.
        let idx = ((u * 7.0).floor() as usize).min(6);
        let rgb = MAIN_BARS_SRGB.get(idx).copied().unwrap_or([0.0, 0.0, 0.0]);
        linear_rgb(rgb, 0.75, opacity)
    } else if v >= 0.25 {
        // Middle castellation strip.
        let idx = ((u * 7.0).floor() as usize).min(6);
        let rgb = CASTELLATION_SRGB
            .get(idx)
            .copied()
            .unwrap_or([0.0, 0.0, 0.0]);
        linear_rgb(rgb, 0.75, opacity)
    } else {
        // Lower PLUGE + reference white/black calibration row.
        if u < 0.18 {
            linear_rgb([0.0, 0.16, 0.32], 1.0, opacity) // -I reference
        } else if u < 0.36 {
            linear_rgb([1.0, 1.0, 1.0], 1.0, opacity) // 100% Reference White
        } else if u < 0.54 {
            linear_rgb([0.22, 0.0, 0.42], 1.0, opacity) // +Q reference
        } else if u < 0.715 {
            linear_rgb([0.06, 0.06, 0.06], 1.0, opacity) // Reference Black
        } else if u < 0.762 {
            linear_rgb([0.02, 0.02, 0.02], 1.0, opacity) // Sub-black PLUGE
        } else if u < 0.810 {
            linear_rgb([0.06, 0.06, 0.06], 1.0, opacity) // Reference Black
        } else if u < 0.857 {
            linear_rgb([0.11, 0.11, 0.11], 1.0, opacity) // +4% PLUGE
        } else {
            linear_rgb([0.06, 0.06, 0.06], 1.0, opacity)
        }
    }
}

fn eval_grayscale_chart(u: f32, v: f32, opacity: f32) -> Rgba32F {
    let val = if v >= 0.66 {
        // Smooth perceptual sRGB ramp (0% -> 100%).
        u
    } else if v >= 0.33 {
        // 11-step calibration wedge (0%, 10%, ..., 100%).
        ((u * 11.0).floor() / 10.0).clamp(0.0, 1.0)
    } else {
        // Linear luminance ramp directly (for scope linearity inspection).
        let lin = safe_clamp_f32(u, 0.0, 1.0);
        return Rgba32F::new(lin, lin, lin, opacity);
    };
    let lin = srgb_to_linear(val);
    Rgba32F::new(lin, lin, lin, opacity)
}

fn eval_calibration_grid(u: f32, v: f32, aspect: f32, divs_y: f32, opacity: f32) -> Rgba32F {
    let divs_x = (divs_y * aspect).max(4.0);
    let gx = (u * divs_x).fract();
    let gy = (v * divs_y).fract();
    let line_x = gx.min(1.0 - gx) * (1.0 / divs_x);
    let line_y = gy.min(1.0 - gy) * (1.0 / divs_y);
    let on_grid = line_x < 0.0022 || line_y < 0.0022;

    let dx = (u - 0.5) * aspect;
    let dy = v - 0.5;
    let r = dx.hypot(dy);
    let on_circle = (r - 0.42).abs() < 0.004 || (r - 0.21).abs() < 0.003;
    let on_axes = dx.abs() < 0.003 || dy.abs() < 0.003;
    let on_safe = ((u - 0.05).abs() < 0.002 || (u - 0.95).abs() < 0.002)
        && (0.05..=0.95).contains(&v)
        || ((v - 0.05).abs() < 0.002 || (v - 0.95).abs() < 0.002) && (0.05..=0.95).contains(&u);

    if on_circle {
        Rgba32F::new(0.95, 0.72, 0.14, opacity)
    } else if on_axes {
        Rgba32F::new(0.20, 0.85, 1.0, opacity)
    } else if on_safe {
        Rgba32F::new(0.85, 0.28, 0.22, opacity)
    } else if on_grid {
        Rgba32F::new(0.32, 0.35, 0.40, opacity)
    } else {
        Rgba32F::new(0.025, 0.028, 0.035, opacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    #[test]
    fn test_bars_renders_all_patterns_deterministically() {
        let plugin = TestBarsGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);
        let mut pool = BufferPool::new();
        let ctx = RenderContext {
            frame_time: 24.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 96, 54),
            rod: RectD::new(0.0, 0.0, 96.0, 54.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        for pat in 0..PATTERN_MODES.len() {
            let mut params = ParamSet::defaults_from(&desc.params);
            params.insert("pattern", ParamValue::Choice(pat));
            let mut a = LinearFrame::try_new(1, 1).expect("frame");
            let mut b = LinearFrame::try_new(1, 1).expect("frame");
            plugin
                .render(&RenderInputs::generator(), &mut a, &params, &ctx, &mut pool)
                .expect("pattern render A");
            plugin
                .render(&RenderInputs::generator(), &mut b, &params, &ctx, &mut pool)
                .expect("pattern render B");
            assert_eq!(a.pixels(), b.pixels());
        }
    }
}
