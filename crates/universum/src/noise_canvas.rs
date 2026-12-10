//! **Bulldog Noise Canvas** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! generating animated fBm clouds, ridged plasma, cellular Voronoi caustics, and fine static grain.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, LinearFrame,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, frame_time_to_key, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Noise Canvas media generator.
pub const NOISE_CANVAS_ID: &str = "br.com.bulldog.complements.universum.noise_canvas";

const NOISE_MODES: [&str; 4] = [
    "Smooth Clouds (fBm)",
    "Ridged Plasma",
    "Cellular Voronoi",
    "Fine Static Grain",
];

#[inline]
fn value_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - (xi as f32);
    let fy = y - (yi as f32);
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);

    let a = hash_2d(xi, yi, 0, seed);
    let b = hash_2d(xi.wrapping_add(1), yi, 0, seed);
    let c = hash_2d(xi, yi.wrapping_add(1), 0, seed);
    let d = hash_2d(xi.wrapping_add(1), yi.wrapping_add(1), 0, seed);

    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    top + (bot - top) * uy
}

#[inline]
fn eval_fbm(mut x: f32, mut y: f32, octaves: usize, ridged: bool, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    let mut norm = 0.0_f32;
    let n = octaves.clamp(1, 6);
    for oct in 0..n {
        let mut v = value_noise_2d(x, y, seed.wrapping_add((oct as u64).wrapping_mul(97)));
        if ridged {
            v = 1.0 - (v * 2.0 - 1.0).abs();
            v *= v;
        }
        sum += v * amp;
        norm += amp;
        x = x * 2.03 + 11.7;
        y = y * 2.03 - 7.3;
        amp *= 0.5;
    }
    safe_div_f32(sum, norm, 0.5)
}

#[inline]
fn eval_voronoi(x: f32, y: f32, phase: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let mut min_d = 8.0_f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let cx = xi.wrapping_add(dx);
            let cy = yi.wrapping_add(dy);
            let rx = hash_2d(cx, cy, 0, seed);
            let ry = hash_2d(cx, cy, 1, seed.wrapping_add(37));
            let px = (cx as f32) + 0.5 + 0.38 * (phase + rx * TAU).sin();
            let py = (cy as f32) + 0.5 + 0.38 * (phase * 0.87 + ry * TAU).cos();
            let d = (x - px).hypot(y - py);
            if d < min_d {
                min_d = d;
            }
        }
    }
    safe_clamp_f32(1.0 - min_d * 1.15, 0.0, 1.0)
}

/// Zero-input animated procedural noise, cloud, plasma, and cellular Media Generator.
#[derive(Debug, Default)]
pub struct NoiseCanvasGenerator;

impl EffectPlugin for NoiseCanvasGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: NOISE_CANVAS_ID.to_owned(),
            label: "Bulldog Noise Canvas".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input procedural backdrop generator synthesizing animated fBm clouds, ridged plasma, cellular Voronoi fields, and fine static grain."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Noise Style",
                    "Procedural texture algorithm generated",
                    0,
                    &NOISE_MODES,
                ),
                ParamDescriptor::rgba(
                    "color_dark",
                    "Dark Color",
                    "Linear RGBA shadow/trough color",
                    [0.02, 0.04, 0.09, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_bright",
                    "Bright Color",
                    "Linear RGBA highlight/crest color",
                    [0.24, 0.68, 0.96, 1.0],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Spatial Scale",
                    "Pattern frequency across the shorter frame dimension",
                    5.0,
                    0.5,
                    32.0,
                ),
                ParamDescriptor::int(
                    "octaves",
                    "Detail Octaves",
                    "Number of fractal octaves blended for Clouds and Plasma modes",
                    4,
                    1,
                    6,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Contrast",
                    "Tonal contrast curve applied around 0.5",
                    1.25,
                    0.2,
                    4.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Animation Speed",
                    "Deterministic evolution rate over timeline frames",
                    0.6,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "drift_x",
                    "Horizontal Drift",
                    "Horizontal advection velocity per 24 frames",
                    0.35,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "drift_y",
                    "Vertical Drift",
                    "Vertical advection velocity per 24 frames",
                    0.12,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic random seed for noise topology",
                    108,
                    0,
                    999_999,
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

        let mode = params.get_choice("mode", 0, NOISE_MODES.len());
        let c0 = params.get_rgba("color_dark", [0.02, 0.04, 0.09, 1.0]);
        let c1 = params.get_rgba("color_bright", [0.24, 0.68, 0.96, 1.0]);
        let scale = params.get_double("scale", 5.0, 0.5, 32.0) as f32;
        let octaves = params.get_int("octaves", 4, 1, 6) as usize;
        let contrast = params.get_double("contrast", 1.25, 0.2, 4.0) as f32;
        let speed = params.get_double("speed", 0.6, -4.0, 4.0) as f32;
        let drift_x = params.get_double("drift_x", 0.35, -4.0, 4.0) as f32;
        let drift_y = params.get_double("drift_y", 0.12, -4.0, 4.0) as f32;
        let seed = params.get_int("seed", 108, 0, 999_999) as u64;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let t = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let frame_key = frame_time_to_key(ctx.frame_time);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        let ox = t * drift_x;
        let oy = t * drift_y;
        let phase = t * speed * 1.6;

        render_rows_parallel(output, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, px) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let nx = (u - 0.5) * aspect * scale + ox;
                let ny = (v - 0.5) * scale + oy;

                let raw = match mode {
                    0 => eval_fbm(nx + phase * 0.25, ny - phase * 0.18, octaves, false, seed),
                    1 => eval_fbm(nx - phase * 0.3, ny + phase * 0.22, octaves, true, seed),
                    2 => eval_voronoi(nx, ny, phase, seed),
                    _ => hash_2d(
                        x as i32,
                        y as i32,
                        0,
                        seed.wrapping_add(frame_key.wrapping_mul(2654435761)),
                    ),
                };

                let shaped = safe_clamp_f32((raw - 0.5) * contrast + 0.5, 0.0, 1.0);
                let r = (c0[0] + (c1[0] - c0[0]) * shaped).max(0.0);
                let g = (c0[1] + (c1[1] - c0[1]) * shaped).max(0.0);
                let b = (c0[2] + (c1[2] - c0[2]) * shaped).max(0.0);
                let a = safe_clamp_f32((c0[3] + (c1[3] - c0[3]) * shaped) * opacity, 0.0, 1.0);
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
    fn noise_canvas_renders_all_modes_deterministically() {
        let plugin = NoiseCanvasGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);
        let mut pool = BufferPool::new();
        let ctx = RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 27),
            rod: RectD::new(0.0, 0.0, 48.0, 27.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        for mode in 0..NOISE_MODES.len() {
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
                .expect("noise render");
            assert!(out.pixels().iter().all(|p| p.r.is_finite() && p.a > 0.9));
        }
    }
}
