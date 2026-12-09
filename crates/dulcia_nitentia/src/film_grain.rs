//! **Bulldog Film Grain** — Dedicated photochemical film grain emulation in linear light.
//!
//! Models resolution-independent silver-halide crystal clumping with Gaussian-like
//! noise statistics, luminance-zone weighting (shadows, midtones, highlights),
//! optional chromatic dye-cloud separation, and strict temporal determinism.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Film Grain effect.
pub const FILM_GRAIN_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.film_grain";

/// Dedicated resolution-independent photochemical film grain generator/overlay.
#[derive(Debug, Default)]
pub struct FilmGrainEffect;

#[inline]
fn smoothstep_unit(t: f32) -> f32 {
    let x = safe_clamp_f32(t, 0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Evaluates bilinearly interpolated value noise with approximate bell-curve distribution
/// (sum of two independent lattice hashes) for organic film-grain statistics.
#[inline]
fn sample_grain_lattice(u: f32, v: f32, frame_key: u64, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let tx = smoothstep_unit(u - fx);
    let ty = smoothstep_unit(v - fy);

    let seed_b = seed.wrapping_add(0x9e37_79b9);

    let h00 =
        0.5 * (hash_2d_signed(ix, iy, frame_key, seed) + hash_2d_signed(ix, iy, frame_key, seed_b));
    let h10 = 0.5
        * (hash_2d_signed(ix.wrapping_add(1), iy, frame_key, seed)
            + hash_2d_signed(ix.wrapping_add(1), iy, frame_key, seed_b));
    let h01 = 0.5
        * (hash_2d_signed(ix, iy.wrapping_add(1), frame_key, seed)
            + hash_2d_signed(ix, iy.wrapping_add(1), frame_key, seed_b));
    let h11 = 0.5
        * (hash_2d_signed(ix.wrapping_add(1), iy.wrapping_add(1), frame_key, seed)
            + hash_2d_signed(ix.wrapping_add(1), iy.wrapping_add(1), frame_key, seed_b));

    let top = h00 + (h10 - h00) * tx;
    let bot = h01 + (h11 - h01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn multi_octave_grain(u: f32, v: f32, softness: f32, frame_key: u64, seed: u64) -> f32 {
    let fine = sample_grain_lattice(u, v, frame_key, seed);
    if softness <= 1e-4 {
        return fine;
    }
    let clump = sample_grain_lattice(
        u * 0.47 + 17.3,
        v * 0.47 - 11.7,
        frame_key,
        seed.wrapping_add(313),
    );
    let blend = safe_clamp_f32(softness * 0.65, 0.0, 0.65);
    fine * (1.0 - blend) + clump * blend
}

impl EffectPlugin for FilmGrainEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_GRAIN_ID.to_owned(),
            label: "Bulldog Film Grain".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Resolution-independent photochemical film grain with luminance-zone response, crystal clumping, and optional chromatic dye separation.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Overall film grain amplitude",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "size",
                    "Grain Size",
                    "Crystal size normalized to the shorter frame dimension",
                    0.0022,
                    0.0005,
                    0.02,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Clump Softness",
                    "Blend between fine silver crystals and softer organic clumping",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "chroma",
                    "Color Saturation",
                    "0.0 produces monochromatic grain; 1.0 produces full chromatic RGB dye-cloud grain",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "shadow_weight",
                    "Shadow Weight",
                    "Grain response in dark shadow tones",
                    0.45,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "midtone_weight",
                    "Midtone Weight",
                    "Grain response in photographic midtones",
                    1.0,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "highlight_weight",
                    "Highlight Weight",
                    "Grain response in bright highlights",
                    0.35,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for temporal grain pattern",
                    77,
                    0,
                    999_999,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and grained result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.28, 0.0, 1.0);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let sw = params.get_double("shadow_weight", 0.45, 0.0, 2.0);
        let mw = params.get_double("midtone_weight", 1.0, 0.0, 2.0);
        let hw = params.get_double("highlight_weight", 0.35, 0.0, 2.0);
        if intensity <= 1e-6 || mix <= 1e-6 || (sw <= 1e-6 && mw <= 1e-6 && hw <= 1e-6) {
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
        let intensity = params.get_double("intensity", 0.28, 0.0, 1.0) as f32;
        let size = params.get_double("size", 0.0022, 0.0005, 0.02) as f32;
        let softness = params.get_double("softness", 0.35, 0.0, 1.0) as f32;
        let chroma = params.get_double("chroma", 0.35, 0.0, 1.0) as f32;
        let shadow_w = params.get_double("shadow_weight", 0.45, 0.0, 2.0) as f32;
        let midtone_w = params.get_double("midtone_weight", 1.0, 0.0, 2.0) as f32;
        let highlight_w = params.get_double("highlight_weight", 0.35, 0.0, 2.0) as f32;
        let seed = params.get_int("seed", 77, 0, 999_999) as u64;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        if intensity <= 1e-6 || mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let frame_key = frame_time_to_key(ctx.frame_time);
        let min_dim = (width.min(height)).max(1) as f32;
        let inv_min = safe_div_f32(1.0, min_dim, 1.0);
        // Lattice frequency in cycles per shorter-dimension unit (isotropic cells across aspect ratios).
        let freq = safe_div_f32(1.0, size.max(0.0005), 450.0);
        let eff_amp = intensity * mix * 0.22;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v_norm = (y as f32 + 0.5) * inv_min;
            let v_lat = v_norm * freq;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let p = src_px.sanitized();
                if p.a <= 1e-6 {
                    *dst_px = Rgba32F::TRANSPARENT;
                    continue;
                }

                let u_norm = (x as f32 + 0.5) * inv_min;
                let u_lat = u_norm * freq;

                // Perceptual tone coordinate in [0, 1] for photographic zone response.
                let luma = p.luma_rec709().max(0.0);
                let tone = safe_clamp_f32(luma, 0.0, 1.0).powf(1.0 / 2.2);
                let inv_tone = 1.0 - tone;
                let w_shadow = inv_tone * inv_tone;
                let w_mid = 4.0 * tone * inv_tone;
                let w_high = tone * tone;
                let zone_weight =
                    (shadow_w * w_shadow + midtone_w * w_mid + highlight_w * w_high).max(0.0);

                // Scale perturbation gently with linear luminance so shadows remain natural
                // and midtones/highlights match perceptual density variation.
                let gain = eff_amp * zone_weight * (0.28 + 0.72 * (luma.min(2.0) + 0.08).sqrt());

                let g_luma = multi_octave_grain(u_lat, v_lat, softness, frame_key, seed);
                let (gr, gg, gb) = if chroma <= 1e-4 {
                    (g_luma, g_luma, g_luma)
                } else {
                    let dr = multi_octave_grain(
                        u_lat * 0.96 + 3.1,
                        v_lat * 0.96 - 5.7,
                        softness,
                        frame_key,
                        seed.wrapping_add(101),
                    );
                    let dg = multi_octave_grain(
                        u_lat * 1.02 - 7.3,
                        v_lat * 1.02 + 2.9,
                        softness,
                        frame_key,
                        seed.wrapping_add(211),
                    );
                    // Blue emulsion layer naturally exhibits slightly coarser dye clouds.
                    let db = multi_octave_grain(
                        u_lat * 0.85 + 11.4,
                        v_lat * 0.85 + 9.1,
                        softness,
                        frame_key,
                        seed.wrapping_add(307),
                    );
                    (
                        g_luma + (dr - g_luma) * chroma,
                        g_luma + (dg - g_luma) * chroma,
                        g_luma + (db - g_luma) * chroma,
                    )
                };

                *dst_px = Rgba32F::new(
                    (p.r + gr * gain).max(0.0),
                    (p.g + gg * gain).max(0.0),
                    (p.b + gb * gain).max(0.0),
                    p.a,
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::image::{decode_host_to_linear, encode_linear_to_host};
    use bulldog_core::{
        BackendKind, ColorSpace, HostImageMut, HostImageRef, NeverAbort, ParamValue, PixelFormat,
        PreMultiplication, RectD, RectI,
    };
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32, frame_time: f64) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time,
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
    fn film_grain_descriptor_and_identity() {
        let effect = FilmGrainEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);

        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("intensity", ParamValue::Double(0.4));
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn film_grain_is_deterministic_and_varies_across_frames() {
        let effect = FilmGrainEffect;
        let mut src = LinearFrame::try_new(64, 48).expect("frame");
        for px in src.pixels_mut() {
            *px = Rgba32F::new(0.25, 0.25, 0.25, 1.0);
        }
        let params = ParamSet::defaults_from(&effect.descriptor().params);
        let mut pool = BufferPool::new();

        let mut out_a = LinearFrame::try_new(64, 48).expect("out_a");
        let mut out_b = LinearFrame::try_new(64, 48).expect("out_b");
        let mut out_t1 = LinearFrame::try_new(64, 48).expect("out_t1");

        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_a,
                &params,
                &test_ctx(64, 48, 5.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(64, 48, 5.0),
                &mut pool,
            )
            .expect("render b");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_t1,
                &params,
                &test_ctx(64, 48, 6.0),
                &mut pool,
            )
            .expect("render t1");

        assert_eq!(out_a.pixels(), out_b.pixels());
        assert_ne!(out_a.pixels(), out_t1.pixels());
    }

    #[test]
    fn film_grain_monochrome_vs_chromatic_and_transparent_alpha() {
        let effect = FilmGrainEffect;
        let mut src = LinearFrame::try_new(32, 32).expect("frame");
        for (idx, px) in src.pixels_mut().iter_mut().enumerate() {
            if idx < 32 {
                *px = Rgba32F::TRANSPARENT;
            } else {
                *px = Rgba32F::new(0.3, 0.3, 0.3, 1.0);
            }
        }
        let mut pool = BufferPool::new();

        let mut mono_params = ParamSet::defaults_from(&effect.descriptor().params);
        mono_params.insert("chroma", ParamValue::Double(0.0));
        mono_params.insert("intensity", ParamValue::Double(0.6));
        let mut out_mono = LinearFrame::try_new(32, 32).expect("mono");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_mono,
                &mono_params,
                &test_ctx(32, 32, 2.0),
                &mut pool,
            )
            .expect("mono render");

        for px in &out_mono.pixels()[..32] {
            assert_eq!(*px, Rgba32F::TRANSPARENT);
        }
        for px in &out_mono.pixels()[32..] {
            assert!((px.r - px.g).abs() <= 1e-6 && (px.g - px.b).abs() <= 1e-6);
        }

        let mut chroma_params = ParamSet::defaults_from(&effect.descriptor().params);
        chroma_params.insert("chroma", ParamValue::Double(1.0));
        chroma_params.insert("intensity", ParamValue::Double(0.6));
        let mut out_chroma = LinearFrame::try_new(32, 32).expect("chroma");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_chroma,
                &chroma_params,
                &test_ctx(32, 32, 2.0),
                &mut pool,
            )
            .expect("chroma render");

        let max_chroma_diff = out_chroma.pixels()[32..]
            .iter()
            .map(|p| (p.r - p.b).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_chroma_diff > 1e-3);
    }

    #[test]
    fn film_grain_luminance_zone_weights_respond_to_midtones_vs_highlights() {
        let effect = FilmGrainEffect;
        let mut mid = LinearFrame::try_new(32, 32).expect("mid");
        let mut hi = LinearFrame::try_new(32, 32).expect("hi");
        for px in mid.pixels_mut() {
            *px = Rgba32F::new(0.22, 0.22, 0.22, 1.0);
        }
        for px in hi.pixels_mut() {
            *px = Rgba32F::new(0.98, 0.98, 0.98, 1.0);
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(0.6));
        params.insert("shadow_weight", ParamValue::Double(0.0));
        params.insert("midtone_weight", ParamValue::Double(1.5));
        params.insert("highlight_weight", ParamValue::Double(0.0));
        params.insert("chroma", ParamValue::Double(0.0));

        let mut pool = BufferPool::new();
        let mut out_mid = LinearFrame::try_new(32, 32).expect("out_mid");
        let mut out_hi = LinearFrame::try_new(32, 32).expect("out_hi");

        effect
            .render(
                &RenderInputs::single(&mid),
                &mut out_mid,
                &params,
                &test_ctx(32, 32, 3.0),
                &mut pool,
            )
            .expect("mid render");
        effect
            .render(
                &RenderInputs::single(&hi),
                &mut out_hi,
                &params,
                &test_ctx(32, 32, 3.0),
                &mut pool,
            )
            .expect("hi render");

        let mid_dev: f32 = out_mid
            .pixels()
            .iter()
            .map(|p| (p.r - 0.22).abs())
            .sum::<f32>();
        let hi_dev: f32 = out_hi
            .pixels()
            .iter()
            .map(|p| (p.r - 0.98).abs())
            .sum::<f32>();
        assert!(mid_dev > hi_dev * 5.0, "mid_dev={mid_dev} hi_dev={hi_dev}");
    }

    #[test]
    fn film_grain_handles_hostile_inputs_and_negative_stride() {
        let effect = FilmGrainEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(f64::NAN));
        params.insert("size", ParamValue::Double(f64::INFINITY));
        params.insert("softness", ParamValue::Double(-5.0));
        let mut pool = BufferPool::new();

        let mut tiny = LinearFrame::try_new(1, 1).expect("1x1");
        tiny.set_pixel(0, 0, Rgba32F::new(f32::NAN, f32::INFINITY, -1.0, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        effect
            .render(
                &RenderInputs::single(&tiny),
                &mut out,
                &params,
                &test_ctx(1, 1, f64::NAN),
                &mut pool,
            )
            .expect("1x1 render");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());

        // Exercise negative-stride host buffer decode -> render -> encode.
        let (w, h) = (16u32, 12u32);
        let stride = (w as usize) * 4 + 12;
        let mut host_in = vec![128u8; stride * (h as usize)];
        let base_offset = stride * ((h as usize) - 1);
        let src_ref = HostImageRef::new(
            &host_in,
            w,
            h,
            PixelFormat::Rgba8,
            -(stride as isize),
            base_offset,
        )
        .expect("neg stride ref");
        let mut lin_in = LinearFrame::try_new(w, h).expect("lin_in");
        decode_host_to_linear(
            &src_ref,
            &mut lin_in,
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            &NeverAbort,
        )
        .expect("decode");

        let default_params = ParamSet::defaults_from(&effect.descriptor().params);
        let mut lin_out = LinearFrame::try_new(w, h).expect("lin_out");
        effect
            .render(
                &RenderInputs::single(&lin_in),
                &mut lin_out,
                &default_params,
                &test_ctx(w, h, 1.0),
                &mut pool,
            )
            .expect("render neg stride");

        let mut dst_mut = HostImageMut::new(
            &mut host_in,
            w,
            h,
            PixelFormat::Rgba8,
            -(stride as isize),
            base_offset,
        )
        .expect("neg stride mut");
        encode_linear_to_host(
            &lin_out,
            &mut dst_mut,
            ColorSpace::Srgb,
            PreMultiplication::UnPreMultiplied,
            &NeverAbort,
        )
        .expect("encode");
    }
}
