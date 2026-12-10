//! **Bulldog Ribbon Wave** — Luminous flowing 3D silk/aurora energy ribbon waves.
//!
//! Analytically renders layered harmonic energy ribbons flowing deterministically across the
//! frame with soft exponential core glow, depth parallax, and dual-color spectral blending.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Ribbon Wave procedural energy effect.
pub const RIBBON_WAVE_ID: &str = "br.com.bulldog.complements.particulae_legales.ribbon_wave";

const MAX_RIBBONS: usize = 12;

/// Procedural layered luminous energy ribbon waves in linear light.
#[derive(Debug, Default)]
pub struct RibbonWaveEffect;

impl EffectPlugin for RibbonWaveEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: RIBBON_WAVE_ID.to_owned(),
            label: "Bulldog Ribbon Wave".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Layered luminous silk and aurora energy ribbons flowing deterministically in linear light with dual-color spectral gradients."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "ribbon_count",
                    "Ribbon Layers",
                    "Number of overlapping harmonic energy ribbons",
                    6,
                    1,
                    MAX_RIBBONS as i32,
                ),
                ParamDescriptor::double(
                    "amplitude",
                    "Wave Amplitude",
                    "Vertical excursion of flowing ribbon waves normalized to frame height",
                    0.22,
                    0.0,
                    0.48,
                ),
                ParamDescriptor::double(
                    "frequency",
                    "Wave Frequency",
                    "Number of harmonic cycles spanning the frame width",
                    1.35,
                    0.25,
                    5.0,
                ),
                ParamDescriptor::double(
                    "thickness",
                    "Ribbon Thickness",
                    "Luminous vertical glow width of each ribbon strand",
                    0.022,
                    0.003,
                    0.12,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Flow Speed",
                    "Deterministic temporal wave phase speed",
                    0.85,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::rgba(
                    "color_a",
                    "Primary Color",
                    "Linear color at the leading ribbon layers",
                    [0.08, 0.78, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_b",
                    "Secondary Color",
                    "Linear color at the trailing ribbon layers",
                    [0.95, 0.22, 0.72, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Intensity",
                    "Master additive emission intensity (0.0 = off)",
                    0.85,
                    0.0,
                    2.5,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.85, 0.0, 2.5);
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
        let ribbon_count = params.get_int("ribbon_count", 6, 1, MAX_RIBBONS as i32) as usize;
        let amplitude = params.get_double("amplitude", 0.22, 0.0, 0.48) as f32;
        let frequency = params.get_double("frequency", 1.35, 0.25, 5.0) as f32;
        let thickness = params.get_double("thickness", 0.022, 0.003, 0.12) as f32;
        let speed = params.get_double("speed", 0.85, 0.0, 4.0) as f32;
        let [ar, ag, ab, _] = params.get_rgba("color_a", [0.08, 0.78, 1.0, 1.0]);
        let [br, bg, bb, _] = params.get_rgba("color_b", [0.95, 0.22, 0.72, 1.0]);
        let opacity = params.get_double("opacity", 0.85, 0.0, 2.5) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32 * speed * 0.06;
        let inv_count = safe_div_f32(1.0, (ribbon_count.saturating_sub(1)).max(1) as f32, 0.0);
        let energy_scale = opacity * safe_div_f32(1.6, (ribbon_count as f32).sqrt(), 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;

                let (mut er, mut eg, mut eb) = (0.0_f32, 0.0_f32, 0.0_f32);
                for i in 0..ribbon_count {
                    let frac = (i as f32) * inv_count;
                    let phase_off = frac * 2.15;
                    let f_i = frequency * (0.85 + 0.35 * frac);
                    let amp_i = amplitude * (0.75 + 0.35 * (frac * TAU * 0.5).sin().abs());

                    let wave_y = 0.5
                        + amp_i
                            * (0.68 * ((u * f_i + t + phase_off) * TAU).sin()
                                + 0.32
                                    * ((u * f_i * 1.9 - t * 1.35 + phase_off * 1.7) * TAU).cos());
                    let dist = (v - wave_y).abs();
                    let w_i = thickness * (0.75 + 0.55 * frac);
                    let norm_d = safe_div_f32(dist, w_i, 99.0);
                    if norm_d < 5.0 {
                        // Crisp bright silk core + wide soft exponential aura.
                        let core = (-norm_d * norm_d * 3.8).exp();
                        let aura = (-norm_d * 1.15).exp() * 0.35;
                        let intensity = (core + aura) * energy_scale * 0.48;

                        // Blend gradient smoothly along both layer depth and horizontal sweep.
                        let grad_t = safe_clamp_f32(0.55 * frac + 0.45 * u, 0.0, 1.0);
                        let cr = ar.max(0.0) + (br.max(0.0) - ar.max(0.0)) * grad_t;
                        let cg = ag.max(0.0) + (bg.max(0.0) - ag.max(0.0)) * grad_t;
                        let cb = ab.max(0.0) + (bb.max(0.0) - ab.max(0.0)) * grad_t;
                        er += cr * intensity;
                        eg += cg * intensity;
                        eb += cb * intensity;
                    }
                }

                if er <= 1e-6 && eg <= 1e-6 && eb <= 1e-6 {
                    *o = clean;
                } else {
                    let pre_r = clean.r.max(0.0) * clean.a + er;
                    let pre_g = clean.g.max(0.0) * clean.a + eg;
                    let pre_b = clean.b.max(0.0) * clean.a + eb;
                    let emit_a = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                    let inv_a = safe_div_f32(1.0, out_a, 0.0);
                    *o = Rgba32F::new(pre_r * inv_a, pre_g * inv_a, pre_b * inv_a, out_a);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn ribbon_wave_renders_luminous_flowing_ribbons_and_respects_identity() {
        let effect = RibbonWaveEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);

        let mut f0_a = pool.acquire(1, 1).unwrap();
        let mut f12 = pool.acquire(1, 1).unwrap();
        let mut f0_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f0_a, &active, &mk_ctx(0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f12, &active, &mk_ctx(12.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f0_b, &active, &mk_ctx(0.0), &mut pool)
            .unwrap();

        assert_eq!(f0_a, f0_b);
        assert_ne!(f0_a, f12);
        assert!(f0_a.pixels().iter().any(|px| px.b > 0.4));
    }
}
