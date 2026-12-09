//! **Bulldog Chroma Displace** — Spectral chromatic refractive displacement filter.
//!
//! Computes a smooth displacement vector from local source luminance gradients, directional
//! luminance, or radial intensity, then samples the source across 5 continuous spectral bands
//! (Red, Amber, Green, Cyan, Blue) to produce glassy prismatic dispersion in linear light.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers Chroma Displace filter.
pub const CHROMA_DISPLACE_ID: &str = "br.com.bulldog.complements.glass_brokers.chroma_displace";

/// 5-tap continuous spectral dispersion offsets and normalized RGB weights (sum to `[1, 1, 1]`).
const SPECTRUM_TAPS: [(f32, [f32; 3]); 5] = [
    (-1.0, [0.55, 0.00, 0.00]),
    (-0.5, [0.45, 0.30, 0.00]),
    (0.0, [0.00, 0.40, 0.00]),
    (0.5, [0.00, 0.30, 0.45]),
    (1.0, [0.00, 0.00, 0.55]),
];

/// Spectral chromatic refractive displacement filter.
#[derive(Debug, Default)]
pub struct ChromaDisplaceEffect;

#[inline]
fn mirror_unit(mut v: f32) -> f32 {
    if !v.is_finite() {
        return 0.5;
    }
    v = v.rem_euclid(2.0);
    if v > 1.0 { 2.0 - v } else { v }
}

#[inline]
fn sample_with_edge(src: &LinearFrame, u: f32, v: f32, edge_mode: usize) -> Rgba32F {
    match edge_mode {
        1 => src.sample_bilinear(u, v, true).sanitized(),
        2 => {
            if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                src.sample_bilinear(u, v, false).sanitized()
            } else {
                Rgba32F::TRANSPARENT
            }
        }
        _ => src
            .sample_bilinear(mirror_unit(u), mirror_unit(v), true)
            .sanitized(),
    }
}

impl EffectPlugin for ChromaDisplaceEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CHROMA_DISPLACE_ID.to_owned(),
            label: "Bulldog Chroma Displace".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Refractive displacement driven by luminance gradients or direction with 5-band continuous spectral RGB chromatic dispersion."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "amount",
                    "Displacement Amount",
                    "Normalized refractive displacement amplitude",
                    0.035,
                    -0.2,
                    0.2,
                ),
                ParamDescriptor::double(
                    "dispersion",
                    "Spectral Dispersion",
                    "Chromatic prism spread separating red, green, and blue refraction indices",
                    0.7,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::choice(
                    "driver_mode",
                    "Displacement Driver",
                    "How displacement vectors are derived from the image",
                    0,
                    &["Gradient Normal", "Directional Luma", "Radial Burst"],
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Direction Angle",
                    "Refraction angle in degrees (used in Directional Luma mode)",
                    25.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "map_softness",
                    "Gradient Smoothness",
                    "Spatial sampling span for luminance gradient estimation",
                    0.01,
                    0.001,
                    0.06,
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Handling",
                    "How displaced coordinates outside the frame are sampled",
                    0,
                    &["Mirror", "Clamp", "Transparent"],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original frame",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let amount = params.get_double("amount", 0.035, -0.2, 0.2);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 || amount.abs() <= 1e-6 {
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

        let amount = params.get_double("amount", 0.035, -0.2, 0.2) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 || amount.abs() <= 1e-6 {
            return output.copy_from(src);
        }

        let dispersion = params.get_double("dispersion", 0.7, 0.0, 2.0) as f32;
        let driver_mode = params.get_choice("driver_mode", 0, 3);
        let angle_rad = (params.get_double("angle_deg", 25.0, -180.0, 180.0) as f32) * (PI / 180.0);
        let map_softness = params.get_double("map_softness", 0.01, 0.001, 0.06) as f32;
        let edge_mode = params.get_choice("edge_mode", 0, 3);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);
        let eps_u = (map_softness * ref_dim * inv_w).max(inv_w);
        let eps_v = (map_softness * ref_dim * inv_h).max(inv_h);
        let dir_x = angle_rad.cos();
        let dir_y = angle_rad.sin();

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

                let (du, dv) = match driver_mode {
                    // Directional Luma: centered luminance pushes along `angle_deg`.
                    1 => {
                        let luma = safe_clamp_f32(base.luma_rec709(), 0.0, 2.0) - 0.5;
                        (dir_x * luma * amount, dir_y * luma * amount)
                    }
                    // Radial Burst: pushes radially outward from frame center weighted by luma.
                    2 => {
                        let rx = u - 0.5;
                        let ry = v - 0.5;
                        let luma = 0.3 + 0.7 * safe_clamp_f32(base.luma_rec709(), 0.0, 2.0);
                        (rx * luma * amount * 2.0, ry * luma * amount * 2.0)
                    }
                    // Gradient Normal: glass-like refraction driven by local luminance slope.
                    _ => {
                        let lx_p = src.sample_bilinear(u + eps_u, v, true).luma_rec709();
                        let lx_m = src.sample_bilinear(u - eps_u, v, true).luma_rec709();
                        let ly_p = src.sample_bilinear(u, v + eps_v, true).luma_rec709();
                        let ly_m = src.sample_bilinear(u, v - eps_v, true).luma_rec709();
                        let gx = safe_clamp_f32(lx_p - lx_m, -2.0, 2.0);
                        let gy = safe_clamp_f32(ly_p - ly_m, -2.0, 2.0);
                        (gx * amount * 2.0, gy * amount * 2.0)
                    }
                };

                let displaced = if dispersion <= 1e-4 {
                    sample_with_edge(src, u + du, v + dv, edge_mode)
                } else {
                    let mut acc_r = 0.0_f32;
                    let mut acc_g = 0.0_f32;
                    let mut acc_b = 0.0_f32;
                    let mut acc_a = 0.0_f32;
                    for &(band_off, w_rgb) in &SPECTRUM_TAPS {
                        let factor = 1.0 + band_off * dispersion * 0.55;
                        let s = sample_with_edge(src, u + du * factor, v + dv * factor, edge_mode);
                        acc_r += s.r * w_rgb[0];
                        acc_g += s.g * w_rgb[1];
                        acc_b += s.b * w_rgb[2];
                        acc_a += s.a * 0.2;
                    }
                    Rgba32F::new(acc_r, acc_g, acc_b, safe_clamp_f32(acc_a, 0.0, 1.0))
                };

                let out_r = base.r + (displaced.r - base.r) * mix;
                let out_g = base.g + (displaced.g - base.g) * mix;
                let out_b = base.b + (displaced.b - base.b) * mix;
                let out_a = safe_clamp_f32(base.a + (displaced.a - base.a) * mix, 0.0, 1.0);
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

    fn mk_ctx(w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: 0.0,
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
    fn chroma_displace_separates_rgb_channels_across_high_contrast_edge_and_respects_identity() {
        let effect = ChromaDisplaceEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("amount", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (48u32, 32u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // High-contrast vertical white/black edge down the center.
        for y in 0..h {
            for x in 0..w {
                let v = if x >= w / 2 { 0.95 } else { 0.05 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("amount", ParamValue::Double(0.08));
        params.insert("dispersion", ParamValue::Double(1.4));
        params.insert("driver_mode", ParamValue::Choice(0));
        params.insert("map_softness", ParamValue::Double(0.04));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &params,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();

        // Chromatic separation splits neutral white/gray into distinct R vs B near the seam.
        let max_chroma_diff = out
            .pixels()
            .iter()
            .map(|p| (p.r - p.b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_chroma_diff > 0.2,
            "spectral dispersion should create strong R/B separation along high-contrast edge: diff={max_chroma_diff}"
        );
    }
}
