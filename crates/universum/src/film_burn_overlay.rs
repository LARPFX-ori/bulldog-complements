//! **Bulldog Film Burn Overlay** — Continuous animated reel-edge film burn and light-leak filter.
//!
//! Generates deterministic multi-octave organic light-leak plumes and incandescent cellulose
//! flares along frame edges or across the full frame in linear HDR light, without requiring a
//! second transition clip.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Film Burn Overlay filter.
pub const FILM_BURN_OVERLAY_ID: &str = "br.com.bulldog.complements.universum.film_burn_overlay";

/// Continuous organic film-burn and incandescent light-leak overlay filter.
#[derive(Debug, Default)]
pub struct FilmBurnOverlayEffect;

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
fn fbm_3(u: f32, v: f32, seed: u64) -> f32 {
    let n0 = value_noise_2d(u, v, seed);
    let n1 = value_noise_2d(u * 2.05 + 7.3, v * 2.05 - 5.1, seed.wrapping_add(41));
    let n2 = value_noise_2d(u * 4.13 - 3.7, v * 4.13 + 11.9, seed.wrapping_add(109));
    n0 * 0.5714 + n1 * 0.2857 + n2 * 0.1429
}

#[inline]
fn screen_channel(base: f32, add: f32) -> f32 {
    let b = base.max(0.0);
    let a = add.max(0.0);
    let base_sdr = b.min(1.0);
    let add_sdr = a.min(1.0);
    let screened = 1.0 - (1.0 - base_sdr) * (1.0 - add_sdr);
    screened + (b - base_sdr) + (a - add_sdr) * 0.5
}

impl EffectPlugin for FilmBurnOverlayEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_BURN_OVERLAY_ID.to_owned(),
            label: "Bulldog Film Burn Overlay".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Continuous animated reel-edge film burn and warm incandescent light-leak overlay with organic billowing plumes in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Burn Intensity",
                    "Overall linear emission gain of the film burn overlay",
                    0.65,
                    0.0,
                    2.5,
                ),
                ParamDescriptor::choice(
                    "edge_bias",
                    "Leak Placement",
                    "Where light leaks concentrate on the frame",
                    0,
                    &[
                        "Left & Right Edges",
                        "Top & Bottom Edges",
                        "Corner Bloom",
                        "Full Frame Wash",
                    ],
                ),
                ParamDescriptor::double(
                    "burn_scale",
                    "Plume Scale",
                    "Spatial frequency of the organic cellulose flare clouds",
                    3.2,
                    1.0,
                    12.0,
                ),
                ParamDescriptor::double(
                    "flicker_speed",
                    "Animation Speed",
                    "Rate of deterministic reel flicker and plume drift over time",
                    1.2,
                    0.0,
                    6.0,
                ),
                ParamDescriptor::rgba(
                    "warm_color",
                    "Outer Flare Color",
                    "Primary amber-crimson light leak tint",
                    [1.0, 0.34, 0.05, 1.0],
                ),
                ParamDescriptor::rgba(
                    "hot_color",
                    "Core Overexpose Color",
                    "Incandescent highlight tint at dense burn peaks",
                    [1.0, 0.92, 0.62, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Linear compositing mode for the light leak",
                    0,
                    &["Add", "Screen"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Random Seed",
                    "Deterministic seed for organic leak structure",
                    17,
                    0,
                    9999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.65, 0.0, 2.5);
        if intensity <= 1e-6 {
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

        let intensity = params.get_double("intensity", 0.65, 0.0, 2.5) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let edge_bias = params.get_choice("edge_bias", 0, 4);
        let burn_scale = params.get_double("burn_scale", 3.2, 1.0, 12.0) as f32;
        let flicker_speed = params.get_double("flicker_speed", 1.2, 0.0, 6.0) as f32;
        let warm = params.get_rgba("warm_color", [1.0, 0.34, 0.05, 1.0]);
        let hot = params.get_rgba("hot_color", [1.0, 0.92, 0.62, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 2);
        let seed = params.get_int("seed", 17, 0, 9999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let t_sec = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32 * flicker_speed;
        let drift_x = t_sec * 0.42;
        let drift_y = t_sec * 0.68;
        let pulse_a = 0.68 + 0.32 * (t_sec * TAU * 0.47 + (seed as f32) * 0.73).sin();
        let pulse_b = 0.64 + 0.36 * (t_sec * TAU * 0.83 + (seed as f32) * 1.31).cos();

        let inv_w = safe_div_f32(1.0, width as f32, 0.0);
        let inv_h = safe_div_f32(1.0, height as f32, 0.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        let warm_r = warm[0].max(0.0);
        let warm_g = warm[1].max(0.0);
        let warm_b = warm[2].max(0.0);
        let hot_r = hot[0].max(0.0);
        let hot_g = hot[1].max(0.0);
        let hot_b = hot[2].max(0.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                // Two counter-drifting organic fBm clouds for natural analog leak motion.
                let cloud_a = fbm_3(
                    u * burn_scale + drift_x,
                    v * burn_scale * 0.72 + drift_y,
                    seed.wrapping_add(11),
                );
                let cloud_b = fbm_3(
                    u * burn_scale * 1.45 - drift_y * 0.7,
                    v * burn_scale * 1.15 + drift_x * 0.9,
                    seed.wrapping_add(79),
                );
                let organic = safe_clamp_f32(cloud_a * 0.62 + cloud_b * 0.38, 0.0, 1.0);

                // Spatial leak envelope according to placement mode.
                let spatial = match edge_bias {
                    0 => {
                        // Left & Right sprocket-edge light leaks.
                        let left = (-u * 3.6).exp() * pulse_a;
                        let right = (-(1.0 - u) * 3.6).exp() * pulse_b;
                        let band = 0.55 + 0.45 * smoothstep(0.15, 0.85, cloud_b);
                        (left + right) * band
                    }
                    1 => {
                        // Top & Bottom gate-edge light leaks.
                        let bot = (-v * 3.6).exp() * pulse_a;
                        let top = (-(1.0 - v) * 3.6).exp() * pulse_b;
                        let band = 0.55 + 0.45 * smoothstep(0.15, 0.85, cloud_a);
                        (bot + top) * band
                    }
                    2 => {
                        // Opposite diagonal corner blooms.
                        let c1x = 0.08 + 0.06 * (t_sec * 1.1).sin();
                        let c1y = 0.12 + 0.06 * (t_sec * 0.9).cos();
                        let c2x = 0.92 - 0.06 * (t_sec * 0.8).cos();
                        let c2y = 0.88 - 0.06 * (t_sec * 1.2).sin();
                        let d1 = (u - c1x).hypot(v - c1y);
                        let d2 = (u - c2x).hypot(v - c2y);
                        (-d1 * 3.1).exp() * pulse_a + (-d2 * 3.1).exp() * pulse_b
                    }
                    _ => {
                        // Full-frame organic billowing light wash.
                        let breath = 0.5 * (pulse_a + pulse_b);
                        (0.35 + 0.65 * smoothstep(0.25, 0.85, organic)) * breath
                    }
                };

                let leak_raw = spatial * (0.35 + 1.15 * smoothstep(0.22, 0.88, organic));
                let energy = (leak_raw * intensity).max(0.0);

                if energy <= 1e-6 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                // Transition smoothly from outer amber-crimson flare to hot incandescent core.
                let hot_mix = smoothstep(0.45, 1.35, energy);
                let er = (warm_r + (hot_r - warm_r) * hot_mix) * energy;
                let eg = (warm_g + (hot_g - warm_g) * hot_mix) * energy;
                let eb = (warm_b + (hot_b - warm_b) * hot_mix) * energy;

                let (out_r, out_g, out_b) = if blend_mode == 1 {
                    (
                        screen_channel(base.r, er),
                        screen_channel(base.g, eg),
                        screen_channel(base.b, eb),
                    )
                } else {
                    (
                        base.r.max(0.0) + er,
                        base.g.max(0.0) + eg,
                        base.b.max(0.0) + eb,
                    )
                };

                let emit_alpha = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                let out_a = safe_clamp_f32(base.a.max(emit_alpha), 0.0, 1.0);
                *dst = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(out_r, out_g, out_b, out_a)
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
    fn film_burn_overlay_warms_edges_deterministically_and_respects_identity() {
        let effect = FilmBurnOverlayEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 36u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.08, 0.08, 0.1, 1.0));
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("intensity", ParamValue::Double(1.1));
        active.insert("edge_bias", ParamValue::Choice(0));

        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        let mut out_later = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &active, &mk_ctx(w, h, 4.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &active, &mk_ctx(w, h, 4.0), &mut pool)
            .unwrap();
        effect
            .render(
                &inputs,
                &mut out_later,
                &active,
                &mk_ctx(w, h, 28.0),
                &mut pool,
            )
            .unwrap();

        assert_eq!(out_a, out_b, "render must be deterministic per frame_time");
        assert_ne!(out_a, out_later, "reel flicker must animate across time");

        // Edge pixels receive significantly more warm red emission than center pixels.
        let mut edge_r = 0.0_f32;
        let mut mid_r = 0.0_f32;
        for y in 0..h {
            edge_r += out_a.get_pixel(1, y).unwrap().r + out_a.get_pixel(w - 2, y).unwrap().r;
            mid_r += out_a.get_pixel(w / 2, y).unwrap().r * 2.0;
        }
        assert!(
            edge_r > mid_r * 1.4,
            "left/right edge bias should brighten edges more than center: edge={edge_r} mid={mid_r}"
        );
    }
}
