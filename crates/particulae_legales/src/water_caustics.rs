//! **Bulldog Water Caustics** — Procedural refractive optical caustic light networks.
//!
//! Computes dual-layer animated Voronoi cellular ridges (`F2 - F1`) with optional prismatic
//! spectral dispersion, composited cleanly in linear HDR light.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Water Caustics effect.
pub const WATER_CAUSTICS_ID: &str = "br.com.bulldog.complements.particulae_legales.water_caustics";

/// Procedural animated refractive water caustics generator/overlay.
#[derive(Debug, Default)]
pub struct WaterCausticsEffect;

/// Evaluates animated cellular ridge intensity (high on Voronoi cell boundaries where `F2 ≈ F1`).
#[inline]
fn caustic_ridge(u: f32, v: f32, t: f32, sharpness: f32, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -100_000.0, 100_000.0) as i32;
    let iy = safe_clamp_f32(fy, -100_000.0, 100_000.0) as i32;

    let mut d1 = 10.0_f32;
    let mut d2 = 10.0_f32;

    for dy in -1..=1 {
        for dx in -1..=1 {
            let cx = ix.wrapping_add(dx);
            let cy = iy.wrapping_add(dy);
            let h_x = hash_2d(cx, cy, 0, seed);
            let h_y = hash_2d(cx, cy, 1, seed.wrapping_add(79));
            let phase = hash_2d(cx, cy, 2, seed.wrapping_add(197)) * TAU;

            // Smooth orbital cell site motion produces liquid undulating caustic filaments.
            let px = (cx as f32) + 0.5 + 0.36 * (t + phase + h_x * TAU).cos();
            let py = (cy as f32) + 0.5 + 0.36 * (t * 0.87 + phase * 1.3 + h_y * TAU).sin();

            let dist = ((u - px).powi(2) + (v - py).powi(2)).sqrt();
            if dist < d1 {
                d2 = d1;
                d1 = dist;
            } else if dist < d2 {
                d2 = dist;
            }
        }
    }

    let edge = (d2 - d1).max(0.0);
    // Sharp bright optical filament concentrated along Voronoi boundary ridges.
    (-edge * (3.5 + sharpness * 8.5)).exp()
}

#[inline]
fn layered_caustics(u: f32, v: f32, t: f32, sharpness: f32, seed: u64) -> f32 {
    let c1 = caustic_ridge(u, v, t, sharpness, seed);
    let c2 = caustic_ridge(
        u * 1.48 + 3.7 - t * 0.08,
        v * 1.48 - 2.3 + t * 0.06,
        -t * 0.75,
        sharpness,
        seed.wrapping_add(401),
    );
    (c1 * 0.68 + c2 * 0.52).min(2.0)
}

impl EffectPlugin for WaterCausticsEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: WATER_CAUSTICS_ID.to_owned(),
            label: "Bulldog Water Caustics".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Procedural animated refractive water caustics with dual-layer cellular ridge interference and optional prismatic RGB dispersion."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master optical emission gain of the caustic filaments",
                    0.75,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Cell Scale",
                    "Spatial density of caustic light cells across frame height",
                    5.5,
                    1.0,
                    20.0,
                ),
                ParamDescriptor::double(
                    "sharpness",
                    "Filament Focus",
                    "Focuses light into crisp narrow caustic threads vs soft ripples",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Wave Speed",
                    "Animation rate of the undulating water surface",
                    0.65,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "dispersion",
                    "Prismatic Split",
                    "Subtle chromatic RGB offset mimicking refractive wavelength dispersion",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Caustic Tint",
                    "Linear RGBA tint of the refracted caustic light",
                    [0.55, 0.92, 1.0, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How caustic light combines with the source frame",
                    0,
                    &["Add (Linear)", "Screen", "Caustics Only"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for caustic cell layout",
                    808,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mode = params.get_choice("blend_mode", 0, 3);
        let intensity = params.get_double("intensity", 0.75, 0.0, 3.0);
        if mode != 2 && intensity <= 1e-6 {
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
        let intensity = params.get_double("intensity", 0.75, 0.0, 3.0) as f32;
        let blend_mode = params.get_choice("blend_mode", 0, 3);
        if blend_mode != 2 && intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let scale = params.get_double("scale", 5.5, 1.0, 20.0) as f32;
        let sharpness = params.get_double("sharpness", 0.55, 0.0, 1.0) as f32;
        let speed = params.get_double("speed", 0.65, 0.0, 4.0) as f32;
        let dispersion = params.get_double("dispersion", 0.28, 0.0, 1.0) as f32;
        let col = params.get_rgba("color", [0.55, 0.92, 1.0, 1.0]);
        let seed = params.get_int("seed", 808, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0) as f32 * 0.14 * speed;
        let disp_shift = dispersion * 0.075;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h * scale;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w * aspect * scale;
                let base = src_px.sanitized();

                let (cr, cg, cb) = if disp_shift <= 1e-4 {
                    let c = layered_caustics(u, v, t, sharpness, seed);
                    (c, c, c)
                } else {
                    let r =
                        layered_caustics(u + disp_shift, v + disp_shift * 0.5, t, sharpness, seed);
                    let g = layered_caustics(u, v, t, sharpness, seed);
                    let b =
                        layered_caustics(u - disp_shift, v - disp_shift * 0.5, t, sharpness, seed);
                    (r, g, b)
                };

                let lr = cr * col[0] * intensity;
                let lg = cg * col[1] * intensity;
                let lb = cb * col[2] * intensity;

                *dst_px = match blend_mode {
                    2 => Rgba32F::new(lr.max(0.0), lg.max(0.0), lb.max(0.0), 1.0),
                    1 => {
                        let scr = |s: f32, l: f32| {
                            let sc = s.max(0.0);
                            let lc = safe_clamp_f32(l, 0.0, 1.0);
                            sc + lc - sc.min(1.0) * lc
                        };
                        Rgba32F::new(scr(base.r, lr), scr(base.g, lg), scr(base.b, lb), base.a)
                    }
                    _ => Rgba32F::new(
                        (base.r + lr).max(0.0),
                        (base.g + lg).max(0.0),
                        (base.b + lb).max(0.0),
                        base.a,
                    ),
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

    fn test_ctx(width: u32, height: u32, t: f64) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: t,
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
    fn water_caustics_identity_determinism_and_filaments() {
        let effect = WaterCausticsEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("intensity", ParamValue::Double(1.0));
        let mut src = LinearFrame::try_new(32, 32).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        let mut out_a = LinearFrame::try_new(32, 32).expect("out_a");
        let mut out_b = LinearFrame::try_new(32, 32).expect("out_b");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_a,
                &params,
                &test_ctx(32, 32, 2.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(32, 32, 2.0),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());
        let min_b = out_a
            .pixels()
            .iter()
            .map(|p| p.b)
            .fold(f32::INFINITY, f32::min);
        let max_b = out_a.pixels().iter().map(|p| p.b).fold(0.0_f32, f32::max);
        assert!(
            max_b - min_b > 0.2,
            "expected high-contrast caustic filaments: min={min_b} max={max_b}"
        );
    }
}
