//! **Bulldog Continuus** — General-purpose finishing, blur, stylize, and compositing suite.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs,
    Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
};

/// OpenFX identifier for the Continuus Soft Blur effect.
pub const SOFT_BLUR_ID: &str = "br.com.bulldog.complements.continuus.soft_blur";

/// Resolution-independent linear-light Gaussian approximation blur with RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct SoftBlurEffect;

impl SoftBlurEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let norm_r = params.get_double("radius", 0.015, 0.0, 0.25);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if norm_r <= 1e-6 || mix <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (norm_r * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for SoftBlurEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SOFT_BLUR_ID.to_owned(),
            label: "Bulldog Soft Blur".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Resolution-independent multi-pass linear-light blur with premultiplied alpha preservation.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "radius",
                    "Radius",
                    "Blur radius normalized to the shorter frame dimension",
                    0.015,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and blurred result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let radius = params.get_double("radius", 0.015, 0.0, 0.25);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if radius <= 1e-6 || mix <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::radius_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::radius_padding(render_window, params);
        render_window.expand(pad, pad)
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
        let radius_norm = params.get_double("radius", 0.015, 0.0, 0.25);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let radius_px =
            normalized_radius_to_pixels(radius_norm, src.width(), src.height(), MAX_BLUR_RADIUS_PX);

        if radius_px == 0 || mix <= 1e-6 {
            return output.copy_from(src);
        }

        let mut scratch = pool.acquire(src.width(), src.height())?;
        let res = gaussian_approx_blur(src, output, &mut scratch, radius_px, ctx.abort);
        pool.release(scratch);
        res?;

        if mix < 1.0 - 1e-6 {
            let width = output.width() as usize;
            let src_pixels = src.pixels();
            render_rows_parallel(output, ctx.abort, |y, row| {
                let start = (y as usize).saturating_mul(width);
                if let Some(s_row) = src_pixels.get(start..start + width) {
                    for (s, o) in s_row.iter().zip(row.iter_mut()) {
                        *o = s.lerp(*o, mix);
                    }
                }
            })?;
        }

        Ok(())
    }
}

/// OpenFX identifier for the Continuus Brightness Matte effect.
pub const BRIGHTNESS_MATTE_ID: &str = "br.com.bulldog.complements.continuus.brightness_matte";

/// Keeps pixels brighter than `threshold` (perceptual 0..1) with a `softness` ramp on both
/// sides; `invert` keeps the darker pixels instead. Only alpha changes.
#[inline]
#[must_use]
pub fn brightness_matte(px: Rgba32F, threshold: f32, softness: f32, invert: bool) -> Rgba32F {
    let p = px.sanitized();
    let luma = p.luma_rec709().max(0.0);
    let level = safe_clamp_f32(
        Rgba32F::new(luma, luma, luma, 1.0)
            .from_linear(ColorSpace::Srgb)
            .r,
        0.0,
        1.0,
    );
    let keep = if softness <= 1e-6 {
        if level >= threshold { 1.0 } else { 0.0 }
    } else {
        let t = safe_clamp_f32((level - threshold + softness) / (2.0 * softness), 0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let keep = if invert { 1.0 - keep } else { keep };
    let a = p.a * keep;
    if a <= 1e-6 {
        Rgba32F::TRANSPARENT
    } else {
        Rgba32F::new(p.r, p.g, p.b, a)
    }
}

/// Builds transparency from image brightness (keeps highlights or, inverted, shadows).
#[derive(Debug, Default)]
pub struct BrightnessMatteEffect;

impl EffectPlugin for BrightnessMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: BRIGHTNESS_MATTE_ID.to_owned(),
            label: "Bulldog Brightness Matte".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Makes pixels transparent by brightness, keeping highlights (or shadows when inverted) with a soft edge.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Perceptual brightness where pixels start to be kept (0 = keep everything)",
                    0.2,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Width of the soft transition around the threshold",
                    0.05,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert",
                    "Keep the dark pixels instead of the bright ones",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let threshold = params.get_double("threshold", 0.2, 0.0, 1.0);
        let softness = params.get_double("softness", 0.05, 0.0, 0.5);
        let invert = params.get_bool("invert", false);
        (threshold <= 1e-6 && softness <= 1e-6 && !invert).then_some(IdentityClip::Source)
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
        let threshold = params.get_double("threshold", 0.2, 0.0, 1.0) as f32;
        let softness = params.get_double("softness", 0.05, 0.0, 0.5) as f32;
        let invert = params.get_bool("invert", false);
        let width = src.width();
        output.resize_clear(width, src.height())?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = brightness_matte(*s, threshold, softness, invert);
                }
            }
        })
    }
}

/// Returns static descriptors for every plugin in the Continuus suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Continuus suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![Box::new(SoftBlurEffect), Box::new(BrightnessMatteEffect)]
}

bulldog_ofx::register_ofx_suite!(
    (
        CONTINUUS_SOFT_BLUR,
        c"br.com.bulldog.complements.continuus.soft_blur",
        1,
        0,
        || Box::new(SoftBlurEffect)
    ),
    (
        CONTINUUS_BRIGHTNESS_MATTE,
        c"br.com.bulldog.complements.continuus.brightness_matte",
        1,
        0,
        || Box::new(BrightnessMatteEffect)
    ),
);

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use std::collections::BTreeMap;

    use bulldog_core::{EffectContext, ParamValue, PixelFormat, PreMultiplication};
    use bulldog_ofx::mock_host::{MockImageSpec, MockLifecycleRequest, run_mock_lifecycle};
    use bulldog_ofx::{K_OFX_STAT_OK, validate_suite};

    use super::*;

    #[test]
    fn continuus_descriptors_are_valid() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        assert_eq!(ofx_plugin_count(), 2);
        assert!(!ofx_plugin(0).is_null());
        assert!(ofx_plugin(-1).is_null());
        assert!(!ofx_plugin(1).is_null());
        assert!(ofx_plugin(2).is_null());
    }

    #[test]
    fn soft_blur_full_ofx_lifecycle_and_hostile_params() {
        let w = 32u32;
        let h = 32u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        // Bright white impulse at center
        let center = ((16 * w + 16) * 4) as usize;
        src[center..center + 4].copy_from_slice(&[255, 255, 255, 255]);

        let mut clips = BTreeMap::new();
        clips.insert(
            "Source".to_owned(),
            MockImageSpec::tightly_packed(
                src.clone(),
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; (w * h * 4) as usize],
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );

        let mut overrides = BTreeMap::new();
        overrides.insert("radius".to_owned(), ParamValue::Double(0.1));
        overrides.insert("mix".to_owned(), ParamValue::Double(1.0));

        // SAFETY: `OfxGetPlugin(0)` returns a static exported `OfxPlugin`.
        let report = unsafe {
            run_mock_lifecycle(
                ofx_plugin(0),
                MockLifecycleRequest {
                    context: EffectContext::Filter,
                    time: 10.0,
                    clips,
                    param_overrides: overrides,
                    aborted: false,
                },
            )
        }
        .unwrap();

        assert_eq!(report.load_status, K_OFX_STAT_OK);
        assert_eq!(report.describe_status, K_OFX_STAT_OK);
        assert_eq!(report.render_status, K_OFX_STAT_OK);
        assert_eq!(report.destroy_status, K_OFX_STAT_OK);
        assert_eq!(report.released_images, 2);
        // RoD must expand when radius > 0
        assert!(report.rod.x1 < 0.0 && report.rod.x2 > f64::from(w));
        // Neighbor pixel next to impulse must now carry diffused energy
        let neighbor = ((16 * w + 17) * 4) as usize;
        assert!(report.output_bytes[neighbor] > 0);

        // Identity + NaN resilience check
        let mut id_clips = BTreeMap::new();
        id_clips.insert(
            "Source".to_owned(),
            MockImageSpec::tightly_packed(
                src.clone(),
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        id_clips.insert(
            "Output".to_owned(),
            MockImageSpec::tightly_packed(
                vec![0u8; (w * h * 4) as usize],
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        let mut id_overrides = BTreeMap::new();
        id_overrides.insert("radius".to_owned(), ParamValue::Double(0.0));
        id_overrides.insert("mix".to_owned(), ParamValue::Double(f64::NAN));
        let id_report = unsafe {
            run_mock_lifecycle(
                ofx_plugin(0),
                MockLifecycleRequest {
                    context: EffectContext::Filter,
                    time: 10.0,
                    clips: id_clips,
                    param_overrides: id_overrides,
                    aborted: false,
                },
            )
        }
        .unwrap();
        assert_eq!(id_report.is_identity_clip.as_deref(), Some("Source"));
        assert_eq!(id_report.output_bytes, src);
    }

    #[test]
    fn soft_blur_renders_into_larger_expanded_output_window() {
        // Hosts such as Natron hand out an output image covering the expanded RoD,
        // larger than (and offset from) the source image.
        let (w, h, pad) = (32u32, 32u32, 8i32);
        let (ow, oh) = (w + 2 * pad as u32, h + 2 * pad as u32);
        let mut clips = BTreeMap::new();
        clips.insert(
            "Source".to_owned(),
            MockImageSpec::tightly_packed(
                vec![255u8; (w * h * 4) as usize],
                w,
                h,
                PixelFormat::Rgba8,
                PreMultiplication::UnPreMultiplied,
            ),
        );
        let mut output = MockImageSpec::tightly_packed(
            vec![0x55u8; (ow * oh * 4) as usize],
            ow,
            oh,
            PixelFormat::Rgba8,
            PreMultiplication::UnPreMultiplied,
        );
        output.origin = [-pad, -pad];
        clips.insert("Output".to_owned(), output);

        let mut overrides = BTreeMap::new();
        overrides.insert("radius".to_owned(), ParamValue::Double(0.1));
        overrides.insert("mix".to_owned(), ParamValue::Double(1.0));

        // SAFETY: `OfxGetPlugin(0)` returns a static exported `OfxPlugin`.
        let report = unsafe {
            run_mock_lifecycle(
                ofx_plugin(0),
                MockLifecycleRequest {
                    context: EffectContext::Filter,
                    time: 1.0,
                    clips,
                    param_overrides: overrides,
                    aborted: false,
                },
            )
        }
        .unwrap();
        assert_eq!(report.render_status, K_OFX_STAT_OK);

        let alpha = |x: u32, y: u32| report.output_bytes[((y * ow + x) * 4 + 3) as usize];
        let mid = oh / 2;
        // Source center stays opaque; glow spreads into the margin just outside the source
        // and fades out toward the far corner of the window.
        assert!(alpha(ow / 2, mid) > 200);
        assert!(alpha(pad as u32 - 1, mid) > 0);
        assert!(alpha(pad as u32 - 1, mid) < alpha(pad as u32 + 1, mid));
        assert!(alpha(0, 0) < alpha(pad as u32 - 1, mid));
    }

    #[test]
    fn brightness_matte_keeps_bright_drops_dark_with_soft_edge() {
        let px = |v: f32| Rgba32F::new(v, v, v, 1.0);
        // Linear 0.214 is perceptual 0.5.
        assert_eq!(
            brightness_matte(px(0.0), 0.5, 0.05, false),
            Rgba32F::TRANSPARENT
        );
        assert!((brightness_matte(px(1.0), 0.5, 0.05, false).a - 1.0).abs() < 1e-6);
        let edge = brightness_matte(px(0.214_041), 0.5, 0.05, false);
        assert!((edge.a - 0.5).abs() < 1e-3, "{edge:?}");
        // Color is untouched; only alpha moves, and existing alpha is respected.
        let kept = brightness_matte(Rgba32F::new(0.9, 0.5, 0.2, 0.5), 0.1, 0.0, false);
        assert_eq!(kept, Rgba32F::new(0.9, 0.5, 0.2, 0.5));
        // Invert keeps the darks.
        assert!((brightness_matte(px(0.0), 0.5, 0.05, true).a - 1.0).abs() < 1e-6);
        assert_eq!(
            brightness_matte(px(1.0), 0.5, 0.05, true),
            Rgba32F::TRANSPARENT
        );
    }

    #[test]
    fn brightness_matte_identity_and_hostile_pixels() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let mut params = ParamSet::defaults_from(&BrightnessMatteEffect.descriptor().params);
        assert_eq!(BrightnessMatteEffect.is_identity(&params, 0.0), None);
        params.insert("threshold".to_owned(), ParamValue::Double(0.0));
        params.insert("softness".to_owned(), ParamValue::Double(0.0));
        assert_eq!(
            BrightnessMatteEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );
        params.insert("invert".to_owned(), ParamValue::Bool(true));
        assert_eq!(BrightnessMatteEffect.is_identity(&params, 0.0), None);

        let nan = brightness_matte(
            Rgba32F::new(f32::NAN, f32::INFINITY, -1.0, 1.0),
            0.3,
            0.1,
            false,
        );
        for c in [nan.r, nan.g, nan.b, nan.a] {
            assert!(c.is_finite(), "{nan:?}");
        }
    }
}
