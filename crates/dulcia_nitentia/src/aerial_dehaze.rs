//! **Bulldog Aerial Dehaze** — Physical atmospheric haze and veil removal filter.
//!
//! Inverts the atmospheric scattering model `I(x) = J(x)*t(x) + A*(1 - t(x))` using
//! a smoothed dark-channel transmission map (`gaussian_approx_blur`) and automatic
//! airlight estimation to restore clarity, contrast, and saturation in aerial/outdoor shots.

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Aerial Dehaze filter.
pub const AERIAL_DEHAZE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.aerial_dehaze";

/// Atmospheric scattering dehaze and clarity enhancer.
#[derive(Debug, Default)]
pub struct AerialDehazeEffect;

/// Estimates atmospheric veil airlight RGB `[ar, ag, ab]` from the brightest low-chroma samples.
fn estimate_airlight(src: &LinearFrame) -> [f32; 3] {
    let w = src.width();
    let h = src.height();
    if w == 0 || h == 0 {
        return [0.85, 0.88, 0.92];
    }

    let step_x = (w / 48).max(1);
    let step_y = (h / 32).max(1);

    // Track top-scoring hazy sky/veil pixels (high minimum channel = bright low-saturation haze).
    let mut best_score = 0.0_f32;
    let mut best_rgb = [0.85_f32, 0.88, 0.92];
    let mut top_sum = [0.0_f64; 3];
    let mut top_cnt = 0u64;

    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let p = src.get_pixel_clamped(x as i32, y as i32).sanitized();
            if p.a > 0.2 {
                let r = p.r.max(0.0);
                let g = p.g.max(0.0);
                let b = p.b.max(0.0);
                let min_c = r.min(g).min(b);
                if min_c > best_score {
                    best_score = min_c;
                    best_rgb = [r, g, b];
                }
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    if best_score <= 0.05 {
        return [0.85, 0.88, 0.92];
    }

    let thresh = best_score * 0.85;
    y = 0;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let p = src.get_pixel_clamped(x as i32, y as i32).sanitized();
            if p.a > 0.2 {
                let r = p.r.max(0.0);
                let g = p.g.max(0.0);
                let b = p.b.max(0.0);
                if r.min(g).min(b) >= thresh {
                    top_sum[0] += f64::from(r);
                    top_sum[1] += f64::from(g);
                    top_sum[2] += f64::from(b);
                    top_cnt = top_cnt.saturating_add(1);
                }
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    if top_cnt == 0 {
        return [
            best_rgb[0].clamp(0.15, 2.5),
            best_rgb[1].clamp(0.15, 2.5),
            best_rgb[2].clamp(0.15, 2.5),
        ];
    }
    let inv = 1.0 / (top_cnt as f64);
    [
        ((top_sum[0] * inv) as f32).clamp(0.15, 2.5),
        ((top_sum[1] * inv) as f32).clamp(0.15, 2.5),
        ((top_sum[2] * inv) as f32).clamp(0.15, 2.5),
    ]
}

impl EffectPlugin for AerialDehazeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: AERIAL_DEHAZE_ID.to_owned(),
            label: "Bulldog Aerial Dehaze".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Removes atmospheric haze, fog, and aerial veil via smoothed dark-channel transmission inversion with automatic or custom airlight estimation."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "strength",
                    "Dehaze Strength",
                    "Fraction of atmospheric haze removed (0.0 = off, 0.95 = strong)",
                    0.65,
                    0.0,
                    0.95,
                ),
                ParamDescriptor::double(
                    "min_transmission",
                    "Shadow Floor (t0)",
                    "Minimum transmission floor preventing over-crushed sky or noise amplification",
                    0.22,
                    0.08,
                    0.65,
                ),
                ParamDescriptor::double(
                    "smooth_radius",
                    "Transmission Smoothness",
                    "Normalized blur radius applied to the haze depth map to avoid edge halos",
                    0.025,
                    0.002,
                    0.12,
                ),
                ParamDescriptor::boolean(
                    "auto_airlight",
                    "Auto Airlight",
                    "Automatically estimate atmospheric veil color from bright low-saturation sky pixels",
                    true,
                ),
                ParamDescriptor::rgba(
                    "haze_color",
                    "Custom Haze Color",
                    "Manual atmospheric veil tint used when Auto Airlight is disabled",
                    [0.78, 0.84, 0.92, 1.0],
                ),
                ParamDescriptor::double(
                    "vibrance",
                    "Post-Dehaze Vibrance",
                    "Subtle saturation recovery after haze removal",
                    0.15,
                    -0.5,
                    1.0,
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
        let strength = params.get_double("strength", 0.65, 0.0, 0.95);
        let vibrance = params.get_double("vibrance", 0.15, -0.5, 1.0);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 || (strength <= 1e-6 && vibrance.abs() <= 1e-6) {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };

        let strength = params.get_double("strength", 0.65, 0.0, 0.95) as f32;
        let vibrance = params.get_double("vibrance", 0.15, -0.5, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 || (strength <= 1e-6 && vibrance.abs() <= 1e-6) {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            output.resize_clear(width, height)?;
            return Ok(());
        }

        let min_t = params.get_double("min_transmission", 0.22, 0.08, 0.65) as f32;
        let smooth_radius = params.get_double("smooth_radius", 0.025, 0.002, 0.12);
        let auto_airlight = params.get_bool("auto_airlight", true);
        let custom_haze = params.get_rgba("haze_color", [0.78, 0.84, 0.92, 1.0]);

        let air = if auto_airlight {
            estimate_airlight(src)
        } else {
            [
                custom_haze[0].clamp(0.1, 2.5),
                custom_haze[1].clamp(0.1, 2.5),
                custom_haze[2].clamp(0.1, 2.5),
            ]
        };
        let inv_ar = safe_div_f32(1.0, air[0], 1.0);
        let inv_ag = safe_div_f32(1.0, air[1], 1.0);
        let inv_ab = safe_div_f32(1.0, air[2], 1.0);

        // Build normalized dark-channel field in pooled buffer and smooth to prevent halos.
        let mut dark_buf = pool.acquire(width, height)?;
        let src_px = src.pixels();
        let w_usize = width as usize;
        render_rows_parallel(&mut dark_buf, ctx.abort, |y, d_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_px.get(start..start + w_usize) {
                for (sp, dst) in s_row.iter().zip(d_row.iter_mut()) {
                    let p = sp.sanitized();
                    let d = (p.r.max(0.0) * inv_ar)
                        .min(p.g.max(0.0) * inv_ag)
                        .min(p.b.max(0.0) * inv_ab)
                        .clamp(0.0, 1.2);
                    *dst = Rgba32F::new(d, d, d, 1.0);
                }
            }
        })?;

        let blur_px = normalized_radius_to_pixels(smooth_radius, width, height, MAX_BLUR_RADIUS_PX);
        let mut smooth_dark = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;
        let blur_res = gaussian_approx_blur(
            &dark_buf,
            &mut smooth_dark,
            &mut scratch,
            blur_px,
            ctx.abort,
        );
        pool.release(dark_buf);
        pool.release(scratch);
        blur_res?;

        output.resize_clear(width, height)?;
        let dark_px = smooth_dark.pixels();

        let render_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_px.get(start..start + w_usize) else {
                return;
            };
            let Some(d_row) = dark_px.get(start..start + w_usize) else {
                return;
            };

            for ((sp, dp), dst) in s_row.iter().zip(d_row.iter()).zip(out_row.iter_mut()) {
                let base = sp.sanitized();
                if base.a <= 1e-6 {
                    *dst = Rgba32F::TRANSPARENT;
                    continue;
                }

                let dark_val = safe_clamp_f32(dp.r, 0.0, 1.0);
                let trans = safe_clamp_f32(1.0 - strength * dark_val, min_t, 1.0);
                let inv_t = safe_div_f32(1.0, trans, 1.0);

                let mut jr = ((base.r - air[0]) * inv_t + air[0]).max(0.0);
                let mut jg = ((base.g - air[1]) * inv_t + air[1]).max(0.0);
                let mut jb = ((base.b - air[2]) * inv_t + air[2]).max(0.0);

                if vibrance.abs() > 1e-5 {
                    let luma = 0.2126 * jr + 0.7152 * jg + 0.0722 * jb;
                    let sat_mul = (1.0 + vibrance).max(0.0);
                    jr = (luma + (jr - luma) * sat_mul).max(0.0);
                    jg = (luma + (jg - luma) * sat_mul).max(0.0);
                    jb = (luma + (jb - luma) * sat_mul).max(0.0);
                }

                *dst = Rgba32F::new(
                    base.r + (jr - base.r) * mix,
                    base.g + (jg - base.g) * mix,
                    base.b + (jb - base.b) * mix,
                    base.a,
                );
            }
        });
        pool.release(smooth_dark);
        render_res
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
    fn aerial_dehaze_increases_contrast_of_hazy_scene_and_respects_identity() {
        let effect = AerialDehazeEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (48u32, 32u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Simulated hazy aerial scene: dark terrain (0.1) + bright roof (0.6) washed out by 50% milky haze (0.85).
        for y in 0..h {
            for x in 0..w {
                let clean = if x < w / 2 { 0.12_f32 } else { 0.55_f32 };
                let hazy = clean * 0.5 + 0.85 * 0.5;
                src.set_pixel(x, y, Rgba32F::new(hazy, hazy, hazy * 1.04, 1.0));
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

        let before_diff = src.get_pixel(3 * w / 4, h / 2).unwrap().luma_rec709()
            - src.get_pixel(w / 4, h / 2).unwrap().luma_rec709();
        let after_diff = out.get_pixel(3 * w / 4, h / 2).unwrap().luma_rec709()
            - out.get_pixel(w / 4, h / 2).unwrap().luma_rec709();
        assert!(
            after_diff > before_diff * 1.35,
            "dehaze should substantially restore scene contrast: before={before_diff} after={after_diff}"
        );
    }
}
