//! **Bulldog Dust Motes** — Stateless floating bokeh atmospheric dust particles.
//!
//! Renders deterministic multi-depth floating dust motes with smooth bokeh disc falloff,
//! gentle sinusoidal buoyancy drift, depth-based defocus blur, and linear-light compositing.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Dust Motes effect.
pub const DUST_MOTES_ID: &str = "br.com.bulldog.complements.particulae_legales.dust_motes";

/// Hard upper bound on floating dust motes per frame (§0.5 bounded work).
pub const MAX_DUST_MOTES: i32 = 240;

#[derive(Clone, Copy)]
struct DustMote {
    x: f32,
    y: f32,
    radius: f32,
    softness: f32,
    brightness: f32,
    rim_boost: f32,
}

/// Deterministic floating atmospheric dust bokeh overlay.
#[derive(Debug, Default)]
pub struct DustMotesEffect;

impl EffectPlugin for DustMotesEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DUST_MOTES_ID.to_owned(),
            label: "Bulldog Dust Motes".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic stateless floating atmospheric dust particles with depth-of-field bokeh discs and gentle sinusoidal drift in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "density",
                    "Density",
                    "Master opacity and emission strength of the dust field",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "count",
                    "Particle Count",
                    "Maximum active floating dust motes (bounded for performance)",
                    72,
                    1,
                    MAX_DUST_MOTES,
                ),
                ParamDescriptor::double(
                    "size",
                    "Bokeh Size",
                    "Base mote radius normalized to frame height",
                    0.022,
                    0.003,
                    0.09,
                ),
                ParamDescriptor::double(
                    "bokeh_softness",
                    "Defocus Softness",
                    "Edge softness and out-of-focus bokeh falloff",
                    0.55,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::double(
                    "drift_speed",
                    "Drift Speed",
                    "Slow buoyancy and ambient air current speed",
                    0.35,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "turbulence",
                    "Float Turbulence",
                    "Amplitude of gentle multi-axis sinusoidal meandering",
                    0.45,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Mote Color",
                    "Linear RGBA tint of illuminated dust motes",
                    [1.0, 0.94, 0.82, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How dust motes composite over the source image",
                    0,
                    &["Add (Linear)", "Screen"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for mote distribution and depth layers",
                    108,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let density = params.get_double("density", 0.55, 0.0, 1.0);
        if density <= 1e-6 {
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
        let density = params.get_double("density", 0.55, 0.0, 1.0) as f32;
        if density <= 1e-6 {
            return output.copy_from(src);
        }

        let count = params.get_int("count", 72, 1, MAX_DUST_MOTES) as usize;
        let base_size = params.get_double("size", 0.022, 0.003, 0.09) as f32;
        let bokeh_soft = params.get_double("bokeh_softness", 0.55, 0.05, 1.0) as f32;
        let drift_speed = params.get_double("drift_speed", 0.35, 0.0, 3.0) as f32;
        let turbulence = params.get_double("turbulence", 0.45, 0.0, 1.5) as f32;
        let col = params.get_rgba("color", [1.0, 0.94, 0.82, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 2);
        let seed = params.get_int("seed", 108, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0) as f32 * 0.04 * drift_speed;

        // Build deterministic particle list analytically once per frame (zero per-pixel alloc).
        let mut rng = DeterministicRng::new(0, seed, 0xD057_1001);
        let mut motes = Vec::with_capacity(count);
        for _ in 0..count {
            let depth = rng.range_f32(0.15, 1.0); // 1.0 = close foreground (larger, softer bokeh)
            let x0 = rng.range_f32(-0.15, 1.15);
            let y0 = rng.range_f32(-0.15, 1.15);
            let vx = rng.range_f32(-0.18, 0.24) * depth;
            let vy = rng.range_f32(-0.08, 0.16) * depth;
            let freq_x = rng.range_f32(0.7, 2.2);
            let freq_y = rng.range_f32(0.6, 1.9);
            let phase_x = rng.range_f32(0.0, TAU);
            let phase_y = rng.range_f32(0.0, TAU);
            let twinkle_freq = rng.range_f32(0.8, 2.6);
            let twinkle_phase = rng.range_f32(0.0, TAU);

            let drift_x = vx * t + (t * freq_x + phase_x).sin() * 0.045 * turbulence * depth;
            let drift_y = vy * t + (t * freq_y + phase_y).cos() * 0.038 * turbulence * depth;
            let wrapped_x = (x0 + drift_x + 0.15).rem_euclid(1.3) - 0.15;
            let wrapped_y = (y0 + drift_y + 0.15).rem_euclid(1.3) - 0.15;

            let radius = base_size * (0.28 + 1.15 * depth * depth);
            let soft = safe_clamp_f32(0.15 + bokeh_soft * 0.75 * depth, 0.08, 0.95);
            let twinkle = 0.65 + 0.35 * (t * twinkle_freq * 2.5 + twinkle_phase).sin();
            let brightness = (0.22 + 0.78 * (1.0 - depth * 0.55)) * twinkle * density;
            let rim_boost = 0.22 * depth;

            motes.push(DustMote {
                x: wrapped_x * aspect,
                y: wrapped_y,
                radius: radius.max(0.001),
                softness: soft,
                brightness,
                rim_boost,
            });
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px_x = (x as f32 + 0.5) * inv_w * aspect;
                let base = src_px.sanitized();

                let mut energy = 0.0_f32;
                for m in &motes {
                    let dy = py - m.y;
                    if dy.abs() > m.radius {
                        continue;
                    }
                    let dx = px_x - m.x;
                    if dx.abs() > m.radius {
                        continue;
                    }
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist >= m.radius {
                        continue;
                    }
                    let nr = dist / m.radius;
                    let inner = 1.0 - m.softness;
                    let disc = if nr <= inner {
                        1.0
                    } else {
                        let edge_t = safe_clamp_f32(
                            safe_div_f32(1.0 - nr, m.softness.max(1e-4), 0.0),
                            0.0,
                            1.0,
                        );
                        edge_t * edge_t * (3.0 - 2.0 * edge_t)
                    };
                    // Subtle optical bokeh rim brightens edge slightly like a real out-of-focus circle.
                    let rim = 1.0 + m.rim_boost * nr * nr;
                    energy += disc * rim * m.brightness;
                }

                if energy <= 1e-6 {
                    *dst_px = base;
                    continue;
                }

                let er = energy * col[0];
                let eg = energy * col[1];
                let eb = energy * col[2];

                let (r, g, b) = if blend_mode == 1 {
                    let scr = |s: f32, e: f32| {
                        let sc = s.max(0.0);
                        let ec = safe_clamp_f32(e, 0.0, 1.0);
                        sc + ec - sc.min(1.0) * ec
                    };
                    (scr(base.r, er), scr(base.g, eg), scr(base.b, eb))
                } else {
                    (
                        (base.r + er).max(0.0),
                        (base.g + eg).max(0.0),
                        (base.b + eb).max(0.0),
                    )
                };

                let out_a = safe_clamp_f32(base.a.max((energy * 0.8).min(1.0)), 0.0, 1.0);
                *dst_px = Rgba32F::new(r, g, b, out_a);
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
    fn dust_motes_identity_determinism_and_motion() {
        let effect = DustMotesEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("density", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("density", ParamValue::Double(0.8));
        let mut src = LinearFrame::try_new(48, 36).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        let mut out_a = LinearFrame::try_new(48, 36).expect("out_a");
        let mut out_b = LinearFrame::try_new(48, 36).expect("out_b");
        let mut out_later = LinearFrame::try_new(48, 36).expect("out_later");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_a,
                &params,
                &test_ctx(48, 36, 4.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(48, 36, 4.0),
                &mut pool,
            )
            .expect("render b");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_later,
                &params,
                &test_ctx(48, 36, 20.0),
                &mut pool,
            )
            .expect("render later");

        assert_eq!(out_a.pixels(), out_b.pixels());
        assert_ne!(out_a.pixels(), out_later.pixels());
        let max_luma = out_a
            .pixels()
            .iter()
            .map(|p| p.luma_rec709())
            .fold(0.0_f32, f32::max);
        assert!(
            max_luma > 0.1,
            "expected visible bokeh dust motes: max_luma={max_luma}"
        );
    }
}
