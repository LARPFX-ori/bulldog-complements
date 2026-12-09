//! **Bulldog Heat Haze** — Procedural rising thermal convection distortion and mirage shimmer.
//!
//! Displaces source coordinates using animated multi-octave fBm convection waves that rise
//! deterministically with `frame_time`, combined with optional heat softening and vertical
//! or radial plume falloff.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Sapphirus Heat Haze filter.
pub const HEAT_HAZE_ID: &str = "br.com.bulldog.complements.sapphirus.heat_haze";

/// Procedural rising thermal air-refraction distortion filter.
#[derive(Debug, Default)]
pub struct HeatHazeEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn value_noise_2d(u: f32, v: f32, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let tx = smoothstep(0.0, 1.0, u - fx);
    let ty = smoothstep(0.0, 1.0, v - fy);

    let h00 = hash_2d(ix, iy, 0, seed);
    let h10 = hash_2d(ix.wrapping_add(1), iy, 0, seed);
    let h01 = hash_2d(ix, iy.wrapping_add(1), 0, seed);
    let h11 = hash_2d(ix.wrapping_add(1), iy.wrapping_add(1), 0, seed);

    let top = h00 + (h10 - h00) * tx;
    let bot = h01 + (h11 - h01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn fbm_3_signed(u: f32, v: f32, seed: u64) -> f32 {
    let n0 = value_noise_2d(u, v, seed);
    let n1 = value_noise_2d(u * 2.07 + 9.3, v * 2.07 - 4.7, seed.wrapping_add(53));
    let n2 = value_noise_2d(u * 4.19 - 6.1, v * 4.19 + 13.2, seed.wrapping_add(131));
    (n0 * 0.5714 + n1 * 0.2857 + n2 * 0.1429) * 2.0 - 1.0
}

#[inline]
fn lerp_rgba(a: Rgba32F, b: Rgba32F, t: f32) -> Rgba32F {
    let f = safe_clamp_f32(t, 0.0, 1.0);
    Rgba32F::new(
        a.r + (b.r - a.r) * f,
        a.g + (b.g - a.g) * f,
        a.b + (b.b - a.b) * f,
        a.a + (b.a - a.a) * f,
    )
}

impl EffectPlugin for HeatHazeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: HEAT_HAZE_ID.to_owned(),
            label: "Bulldog Heat Haze".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Rising thermal convection distortion and mirage shimmer using animated fBm waves with optional vertical or radial plume falloff."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "strength",
                    "Distortion Strength",
                    "Normalized thermal refraction displacement amplitude",
                    0.014,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Turbulence Scale",
                    "Spatial frequency of rising convection ripples",
                    7.5,
                    1.5,
                    28.0,
                ),
                ParamDescriptor::double(
                    "rise_speed",
                    "Rise Speed",
                    "Vertical convection speed across frame time",
                    1.8,
                    -8.0,
                    8.0,
                ),
                ParamDescriptor::double(
                    "wind_drift",
                    "Wind Drift",
                    "Horizontal lateral breeze drift of heat waves",
                    0.25,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Mirage Softness",
                    "Subtle optical blurring induced by turbulent air density",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "falloff_mode",
                    "Plume Mask",
                    "Spatial distribution of thermal shimmer across the frame",
                    0,
                    &["Full Frame", "Rise from Bottom", "Radial Plume"],
                ),
                ParamDescriptor::point2d(
                    "origin",
                    "Heat Origin",
                    "Normalized plume center or vertical rise baseline",
                    [0.5, 0.2],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "radius",
                    "Plume Radius",
                    "Normalized falloff extent of the heat zone",
                    0.45,
                    0.05,
                    1.2,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original frame",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Random Seed",
                    "Deterministic seed for convection noise",
                    23,
                    0,
                    9999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let strength = params.get_double("strength", 0.014, 0.0, 0.08);
        let softness = params.get_double("softness", 0.25, 0.0, 1.0);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 || (strength <= 1e-6 && softness <= 1e-6) {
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

        let strength = params.get_double("strength", 0.014, 0.0, 0.08) as f32;
        let softness = params.get_double("softness", 0.25, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 || (strength <= 1e-6 && softness <= 1e-6) {
            return output.copy_from(src);
        }

        let scale = params.get_double("scale", 7.5, 1.5, 28.0) as f32;
        let rise_speed = params.get_double("rise_speed", 1.8, -8.0, 8.0) as f32;
        let wind_drift = params.get_double("wind_drift", 0.25, -4.0, 4.0) as f32;
        let falloff_mode = params.get_choice("falloff_mode", 0, 3);
        let origin = params.get_point2d("origin", [0.5, 0.2], [-0.5, -0.5], [1.5, 1.5]);
        let radius = params.get_double("radius", 0.45, 0.05, 1.2) as f32;
        let seed = params.get_int("seed", 23, 0, 9999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let aspect = safe_div_f32(wf, hf, 1.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);

        let t_sec = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let drift_u = -t_sec * wind_drift;
        // Negative v offset scrolls noise upward in bottom-up OFX coordinates.
        let drift_v = -t_sec * rise_speed;

        // Softness micro-blur tap spread normalized to UV.
        let blur_u = (strength * 0.45 + 0.002) * softness;
        let blur_v = blur_u * aspect;
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                let plume_mask = match falloff_mode {
                    1 => {
                        // Strongest near bottom baseline `origin[1]`, fading upward over `radius`.
                        let dist_up = (v - origin[1]).max(0.0);
                        1.0 - smoothstep(0.0, radius, dist_up)
                    }
                    2 => {
                        // Rising elongated thermal plume centered at `origin`.
                        let dx = (u - origin[0]) * aspect;
                        let dy = (v - origin[1]) * 0.7;
                        1.0 - smoothstep(radius * 0.25, radius, dx.hypot(dy))
                    }
                    _ => 1.0,
                };

                let eff_w = plume_mask * mix;
                if eff_w <= 1e-6 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                // Stretched convection eddies: taller vertically, faster horizontally.
                let nu = u * scale * aspect + drift_u;
                let nv = v * scale * 0.65 + drift_v;
                let nx = fbm_3_signed(nu, nv, seed.wrapping_add(17));
                let ny = fbm_3_signed(nu + 19.4, nv - 11.8, seed.wrapping_add(89));

                let amp = strength * plume_mask;
                let su = u + nx * amp;
                let sv = v + ny * amp * 1.15;

                let warped = if softness > 1e-4 {
                    let bu = blur_u * plume_mask;
                    let bv = blur_v * plume_mask;
                    let c = src.sample_bilinear(su, sv, true).sanitized();
                    let p1 = src.sample_bilinear(su + bu, sv, true).sanitized();
                    let p2 = src.sample_bilinear(su - bu, sv, true).sanitized();
                    let p3 = src.sample_bilinear(su, sv + bv, true).sanitized();
                    let p4 = src.sample_bilinear(su, sv - bv, true).sanitized();
                    Rgba32F::new(
                        c.r * 0.4 + (p1.r + p2.r + p3.r + p4.r) * 0.15,
                        c.g * 0.4 + (p1.g + p2.g + p3.g + p4.g) * 0.15,
                        c.b * 0.4 + (p1.b + p2.b + p3.b + p4.b) * 0.15,
                        c.a * 0.4 + (p1.a + p2.a + p3.a + p4.a) * 0.15,
                    )
                } else {
                    src.sample_bilinear(su, sv, true).sanitized()
                };

                let res = lerp_rgba(base, warped, eff_w);
                *dst = if res.a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    res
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

    use super::*;

    fn mk_ctx(w: u32, h: u32, t: f64) -> RenderContext<'static> {
        RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn heat_haze_distorts_deterministically_animates_over_time_and_respects_identity() {
        let effect = HeatHazeEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (48u32, 32u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let stripe = if (x / 4) % 2 == 0 { 0.9 } else { 0.1 };
                src.set_pixel(x, y, Rgba32F::new(stripe, stripe * 0.7, 0.3, 1.0));
            }
        }
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("strength", ParamValue::Double(0.04));

        let mut f0_a = pool.acquire(1, 1).unwrap();
        let mut f0_b = pool.acquire(1, 1).unwrap();
        let mut f16 = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f0_a, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f0_b, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f16, &active, &mk_ctx(w, h, 16.0), &mut pool)
            .unwrap();

        assert_eq!(f0_a, f0_b, "heat haze must be deterministic per frame_time");
        assert_ne!(f0_a, f16, "thermal shimmer must animate across frame time");
        assert_ne!(f0_a, src, "active heat haze must displace stripes");
    }
}
