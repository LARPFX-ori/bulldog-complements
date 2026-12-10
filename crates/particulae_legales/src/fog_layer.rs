//! **Bulldog Fog Layer** — Volumetric 2.5D drifting mist and atmospheric ground fog.
//!
//! Evaluates deterministic 3D fBm `(x, y, t)` projected onto a gentle perspective ground
//! plane with adjustable elevation ceiling, directional wind drift, and linear scattering.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_u64,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Fog Layer effect.
pub const FOG_LAYER_ID: &str = "br.com.bulldog.complements.particulae_legales.fog_layer";

/// Deterministic 2.5D volumetric ground mist and atmospheric fog layer.
#[derive(Debug, Default)]
pub struct FogLayerEffect;

#[inline]
fn hash_3d(x: i32, y: i32, z: i32, seed: u64) -> f32 {
    let h = hash_u64(
        (x as u32 as u64).wrapping_mul(0x9e37_79b1_85eb_ca87)
            ^ (y as u32 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
            ^ (z as u32 as u64).wrapping_mul(0x1656_67b1_9e37_79f9)
            ^ seed.wrapping_add(0x27d4_eb2f_1656_67c5),
    );
    ((h >> 40) as f32) * (1.0 / 16_777_216.0)
}

#[inline]
fn smooth(t: f32) -> f32 {
    let x = safe_clamp_f32(t, 0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[inline]
fn value_noise_3d(x: f32, y: f32, z: f32, seed: u64) -> f32 {
    let fx = x.floor();
    let fy = y.floor();
    let fz = z.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let iz = safe_clamp_f32(fz, -1_000_000.0, 1_000_000.0) as i32;

    let tx = smooth(x - fx);
    let ty = smooth(y - fy);
    let tz = smooth(z - fz);

    let c000 = hash_3d(ix, iy, iz, seed);
    let c100 = hash_3d(ix.wrapping_add(1), iy, iz, seed);
    let c010 = hash_3d(ix, iy.wrapping_add(1), iz, seed);
    let c110 = hash_3d(ix.wrapping_add(1), iy.wrapping_add(1), iz, seed);
    let c001 = hash_3d(ix, iy, iz.wrapping_add(1), seed);
    let c101 = hash_3d(ix.wrapping_add(1), iy, iz.wrapping_add(1), seed);
    let c011 = hash_3d(ix, iy.wrapping_add(1), iz.wrapping_add(1), seed);
    let c111 = hash_3d(
        ix.wrapping_add(1),
        iy.wrapping_add(1),
        iz.wrapping_add(1),
        seed,
    );

    let x00 = c000 + (c100 - c000) * tx;
    let x10 = c010 + (c110 - c010) * tx;
    let x01 = c001 + (c101 - c001) * tx;
    let x11 = c011 + (c111 - c011) * tx;

    let y0 = x00 + (x10 - x00) * ty;
    let y1 = x01 + (x11 - x01) * ty;
    y0 + (y1 - y0) * tz
}

#[inline]
fn fbm_3d(x: f32, y: f32, z: f32, seed: u64) -> f32 {
    let n0 = value_noise_3d(x, y, z, seed);
    let n1 = value_noise_3d(
        x * 2.02 + 5.3,
        y * 2.02 - 3.7,
        z * 1.9 + 1.1,
        seed.wrapping_add(31),
    );
    let n2 = value_noise_3d(
        x * 4.05 - 7.1,
        y * 4.05 + 4.9,
        z * 3.7 - 2.3,
        seed.wrapping_add(73),
    );
    let n3 = value_noise_3d(
        x * 8.09 + 2.1,
        y * 8.09 + 8.3,
        z * 7.1 + 4.7,
        seed.wrapping_add(149),
    );
    n0 * 0.5333 + n1 * 0.2667 + n2 * 0.1333 + n3 * 0.0667
}

impl EffectPlugin for FogLayerEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FOG_LAYER_ID.to_owned(),
            label: "Bulldog Fog Layer".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Volumetric 2.5D drifting fog and ground mist driven by deterministic 3D fBm noise with perspective falloff and atmospheric scattering."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "density",
                    "Density",
                    "Maximum fog opacity and scattering density",
                    0.6,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "height_coverage",
                    "Height Coverage",
                    "Vertical reach of the fog bank from the bottom of the frame",
                    0.65,
                    0.1,
                    1.2,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Depth Perspective",
                    "2.5D foreshortening stretching clouds into the distance",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Cloud Scale",
                    "Spatial frequency of the volumetric fog billows",
                    3.2,
                    0.8,
                    12.0,
                ),
                ParamDescriptor::double(
                    "wind_speed",
                    "Wind Speed",
                    "Horizontal advection speed of the fog bank",
                    0.4,
                    -3.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "evolution",
                    "Billow Evolution",
                    "Internal turbulent morphing rate of the fog volume",
                    0.35,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "fog_color",
                    "Fog Color",
                    "Linear RGBA atmospheric scattering tint",
                    [0.72, 0.80, 0.88, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Atmospheric compositing mode (Normal Over or Screen)",
                    0,
                    &["Normal Over", "Screen"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for fog volume structure",
                    204,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let density = params.get_double("density", 0.6, 0.0, 1.0);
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
        let density = params.get_double("density", 0.6, 0.0, 1.0) as f32;
        if density <= 1e-6 {
            return output.copy_from(src);
        }

        let height_cov = params.get_double("height_coverage", 0.65, 0.1, 1.2) as f32;
        let persp = params.get_double("perspective", 0.45, 0.0, 1.0) as f32;
        let scale = params.get_double("scale", 3.2, 0.8, 12.0) as f32;
        let wind_speed = params.get_double("wind_speed", 0.4, -3.0, 3.0) as f32;
        let evolution = params.get_double("evolution", 0.35, 0.0, 2.0) as f32;
        let col = params.get_rgba("fog_color", [0.72, 0.80, 0.88, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 2);
        let seed = params.get_int("seed", 204, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0) as f32 * 0.05;
        let wind_off = t * wind_speed;
        let z_off = t * evolution;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            // Canonical OpenFX Y-up: v = 0.0 is ground/bottom, v = 1.0 is sky/top.
            let v = (y as f32 + 0.5) * inv_h;
            let height_mask = 1.0 - smooth(safe_div_f32(v, height_cov.max(0.05), 1.0));
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            if height_mask <= 1e-5 {
                for (s, d) in s_row.iter().zip(out_row.iter_mut()) {
                    *d = s.sanitized();
                }
                return;
            }

            // 2.5D perspective depth mapping: closer to bottom = closer to camera.
            let depth_scale = 1.0 + persp * v * 2.2;
            let ny = v * scale * depth_scale;

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = src_px.sanitized();

                let nx = (u - 0.5) * aspect * scale * depth_scale - wind_off;
                // Two depth layers for rich parallax volume.
                let near_billow = fbm_3d(nx, ny, z_off, seed);
                let far_billow = fbm_3d(
                    nx * 1.65 - wind_off * 0.45,
                    ny * 1.4 + 3.1,
                    z_off * 0.7,
                    seed.wrapping_add(509),
                );
                let cloud = safe_clamp_f32(
                    (near_billow * 0.65 + far_billow * 0.35 - 0.18) * 1.45,
                    0.0,
                    1.0,
                );
                let fog_a = safe_clamp_f32(cloud * height_mask * density, 0.0, 1.0);

                if fog_a <= 1e-6 {
                    *dst_px = base;
                    continue;
                }

                // Slight self-shadowing: denser bottom pockets are subtly cooler/darker than top wisps.
                let light_shade = 0.78 + 0.22 * (1.0 - cloud * 0.5 + v * 0.35).clamp(0.0, 1.0);
                let fr = col[0] * light_shade;
                let fg = col[1] * light_shade;
                let fb = col[2] * light_shade;

                let (r, g, b, a) = if blend_mode == 1 {
                    let scr = |s: f32, f: f32| {
                        let sc = s.max(0.0);
                        let fc = safe_clamp_f32(f * fog_a, 0.0, 1.0);
                        sc + fc - sc.min(1.0) * fc
                    };
                    (
                        scr(base.r, fr),
                        scr(base.g, fg),
                        scr(base.b, fb),
                        safe_clamp_f32(base.a.max(fog_a), 0.0, 1.0),
                    )
                } else {
                    let fog_px = Rgba32F::new(fr, fg, fb, fog_a);
                    let comp = fog_px.over(base);
                    (comp.r, comp.g, comp.b, comp.a)
                };

                *dst_px = Rgba32F::new(r, g, b, a);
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
    fn fog_layer_identity_determinism_and_height_gradient() {
        let effect = FogLayerEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("density", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("density", ParamValue::Double(0.85));
        params.insert("height_coverage", ParamValue::Double(0.6));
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
                &test_ctx(32, 32, 5.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(32, 32, 5.0),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());

        // Bottom rows (y = 2) should have much stronger fog than top rows (y = 30).
        let bot_avg: f32 = out_a
            .row(2)
            .expect("bot row")
            .iter()
            .map(|p| p.luma_rec709())
            .sum::<f32>()
            / 32.0;
        let top_avg: f32 = out_a
            .row(30)
            .expect("top row")
            .iter()
            .map(|p| p.luma_rec709())
            .sum::<f32>()
            / 32.0;
        assert!(bot_avg > top_avg + 0.08, "bot={bot_avg} top={top_avg}");
    }
}
