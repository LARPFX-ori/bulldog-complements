//! **Bulldog Chrome Finish** — Procedural metallic liquid-chrome reflection shader.
//!
//! Derives smooth surface normals from source luminance gradients and reflects the view
//! vector into a studio multi-band metallic environment map with crisp Phong specular
//! highlights in linear HDR light.

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Chrome Finish filter.
pub const CHROME_FINISH_ID: &str = "br.com.bulldog.complements.sapphirus.chrome_finish";

/// Procedural metallic liquid-chrome surface shading filter.
#[derive(Debug, Default)]
pub struct ChromeFinishEffect;

/// Evaluates a rich multi-band metallic studio environment reflection from a reflected unit vector.
#[inline]
fn eval_studio_env(rx: f32, ry: f32, contrast: f32) -> f32 {
    // Classic chrome horizon signature: bright upper sky, sharp horizon band, dark floor bounce, subtle lower rim.
    let sky = (ry * 0.5 + 0.5).clamp(0.0, 1.0);
    let band_a = (ry * PI * 2.2 + rx * 0.65).sin() * 0.5 + 0.5;
    let band_b = (ry * TAU * 1.75 - rx * 1.1).cos() * 0.5 + 0.5;
    let horizon_gleam = (-(ry * 4.5) * (ry * 4.5)).exp();
    let raw = 0.12 + sky * 0.42 + band_a * 0.28 + band_b * 0.16 + horizon_gleam * 0.58;
    let centered = (raw - 0.5) * contrast + 0.5;
    centered.max(0.02)
}

impl EffectPlugin for ChromeFinishEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CHROME_FINISH_ID.to_owned(),
            label: "Bulldog Chrome Finish".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Transforms footage into reflective liquid metal or brushed chrome using luminance-derived surface normals, studio environment bands, and HDR specular glints."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "relief_depth",
                    "Relief Depth",
                    "Curvature strength of the metallic surface normals",
                    1.6,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "smoothness",
                    "Surface Smoothness",
                    "Normalized gradient span controlling liquid-metal smoothness",
                    0.008,
                    0.001,
                    0.05,
                ),
                ParamDescriptor::double(
                    "env_rotation",
                    "Environment Angle",
                    "Rotation angle of the studio chrome reflection horizon in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "env_contrast",
                    "Reflection Contrast",
                    "Contrast of bright and dark studio reflection bands",
                    1.4,
                    0.2,
                    3.0,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Metal Tint",
                    "Metallic alloy tint (silver, gold, copper, titanium)",
                    [0.90, 0.94, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "preserve_color",
                    "Preserve Source Hue",
                    "Blends original footage chromaticity into the metallic reflection",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "specular",
                    "Specular Glint",
                    "Sharp HDR studio highlight intensity on tilted bevels",
                    0.9,
                    0.0,
                    2.5,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Dry/wet blend with the original source frame",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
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

        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let relief = params.get_double("relief_depth", 1.6, 0.0, 5.0) as f32;
        let smoothness = params.get_double("smoothness", 0.008, 0.001, 0.05) as f32;
        let env_rot = (params.get_double("env_rotation", 0.0, -180.0, 180.0) as f32) * (PI / 180.0);
        let env_contrast = params.get_double("env_contrast", 1.4, 0.2, 3.0) as f32;
        let tint = params.get_rgba("tint", [0.90, 0.94, 1.0, 1.0]);
        let preserve_color = params.get_double("preserve_color", 0.25, 0.0, 1.0) as f32;
        let specular = params.get_double("specular", 0.9, 0.0, 2.5) as f32;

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
        let eps_u = (smoothness * ref_dim * inv_w).max(inv_w);
        let eps_v = (smoothness * ref_dim * inv_h).max(inv_h);

        let cos_e = env_rot.cos();
        let sin_e = env_rot.sin();
        // Normalized studio key light direction for crisp specular glint.
        let lx = 0.42_f32;
        let ly = 0.58_f32;
        let lz = 0.698_f32;

        let tr = tint[0].max(0.0);
        let tg = tint[1].max(0.0);
        let tb = tint[2].max(0.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                if base.a <= 1e-6 {
                    *dst = Rgba32F::TRANSPARENT;
                    continue;
                }

                let u = (x as f32 + 0.5) * inv_w;
                let l_c = safe_clamp_f32(base.luma_rec709(), 0.0, 2.0);
                let l_xp = src.sample_bilinear(u + eps_u, v, true).luma_rec709();
                let l_xm = src.sample_bilinear(u - eps_u, v, true).luma_rec709();
                let l_yp = src.sample_bilinear(u, v + eps_v, true).luma_rec709();
                let l_ym = src.sample_bilinear(u, v - eps_v, true).luma_rec709();

                // Surface normal from heightfield gradient.
                let gx = (l_xm - l_xp) * relief * 2.5;
                let gy = (l_ym - l_yp) * relief * 2.5;
                let inv_n = safe_div_f32(1.0, (gx * gx + gy * gy + 1.0).sqrt(), 1.0);
                let nx = gx * inv_n;
                let ny = gy * inv_n;
                let nz = inv_n;

                // Reflection of view ray `(0, 0, 1)` around normal `N`: `R = 2*(N.V)*N - V`.
                let rx_raw = 2.0 * nz * nx;
                let ry_raw = 2.0 * nz * ny;
                // Rotate environment reflection coordinates and modulate by base luminance phase.
                let rx = rx_raw * cos_e - ry_raw * sin_e;
                let ry = rx_raw * sin_e + ry_raw * cos_e + (l_c - 0.5) * 0.85;

                let env = eval_studio_env(rx, ry, env_contrast);

                // Blinn-Phong specular glint using half-vector `H = normalize(L + V)`.
                let hx = lx;
                let hy = ly;
                let hz = lz + 1.0;
                let inv_h_len = safe_div_f32(1.0, (hx * hx + hy * hy + hz * hz).sqrt(), 1.0);
                let ndoth = (nx * hx * inv_h_len + ny * hy * inv_h_len + nz * hz * inv_h_len)
                    .clamp(0.0, 1.0);
                let spec = ndoth.powf(24.0) * specular;

                // Blend metallic alloy tint with optional source hue preservation.
                let src_hue_r = safe_div_f32(base.r.max(0.0), l_c.max(0.08), 1.0).clamp(0.2, 2.5);
                let src_hue_g = safe_div_f32(base.g.max(0.0), l_c.max(0.08), 1.0).clamp(0.2, 2.5);
                let src_hue_b = safe_div_f32(base.b.max(0.0), l_c.max(0.08), 1.0).clamp(0.2, 2.5);

                let mr = tr * (1.0 - preserve_color + src_hue_r * preserve_color);
                let mg = tg * (1.0 - preserve_color + src_hue_g * preserve_color);
                let mb = tb * (1.0 - preserve_color + src_hue_b * preserve_color);

                let cr = (env * mr + spec * tr).max(0.0);
                let cg = (env * mg + spec * tg).max(0.0);
                let cb = (env * mb + spec * tb).max(0.0);

                *dst = Rgba32F::new(
                    base.r + (cr - base.r) * mix,
                    base.g + (cg - base.g) * mix,
                    base.b + (cb - base.b) * mix,
                    base.a,
                );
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
    fn chrome_finish_shades_metallic_bevel_and_respects_identity() {
        let effect = ChromeFinishEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (48u32, 48u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Smooth radial dome in center produces rich chrome curvature.
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f32 + 0.5) / w as f32 - 0.5;
                let dy = (y as f32 + 0.5) / h as f32 - 0.5;
                let dome = (-(dx * dx + dy * dy) / 0.04).exp();
                src.set_pixel(x, y, Rgba32F::new(dome, dome * 0.9, dome * 0.8, 1.0));
            }
        }

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &active,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();

        assert_ne!(out, src);
        let peak = out
            .pixels()
            .iter()
            .map(|p| p.luma_rec709())
            .fold(0.0_f32, f32::max);
        assert!(
            peak > 1.0,
            "chrome specular glint should produce bright metallic peak: peak={peak}"
        );
    }
}
