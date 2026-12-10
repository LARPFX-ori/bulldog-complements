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

pub mod channel_blur;
pub mod difference_matte;
pub mod displacement_map;
pub mod flash_remove;
pub mod flicker_stabilize;
pub mod frame_blend;
pub mod frame_posterize;
pub mod light_wrap;
pub mod matte_refine;
pub mod median_clean;
pub mod motion_trails;
pub mod painterly_wash;
pub mod rgb_time_shift;
pub mod spill_suppress;
pub use channel_blur::{CHANNEL_BLUR_ID, ChannelBlurEffect};
pub use difference_matte::{DIFFERENCE_MATTE_ID, DifferenceMatteEffect};
pub use displacement_map::{DISPLACEMENT_MAP_ID, DisplacementMapEffect};
pub use flash_remove::{FLASH_REMOVE_ID, FlashRemoveEffect};
pub use flicker_stabilize::{FLICKER_STABILIZE_ID, FlickerStabilizeEffect};
pub use frame_blend::{FRAME_BLEND_ID, FrameBlendEffect};
pub use frame_posterize::{FRAME_POSTERIZE_ID, FramePosterizeEffect};
pub use light_wrap::{LIGHT_WRAP_ID, LightWrapEffect};
pub use matte_refine::{MATTE_REFINE_ID, MatteRefineEffect};
pub use median_clean::{MEDIAN_CLEAN_ID, MedianCleanEffect};
pub use motion_trails::{MOTION_TRAILS_ID, MotionTrailsEffect};
pub use painterly_wash::{PAINTERLY_WASH_ID, PainterlyWashEffect};
pub use rgb_time_shift::{RGB_TIME_SHIFT_ID, RgbTimeShiftEffect};
pub use spill_suppress::{SPILL_SUPPRESS_ID, SpillSuppressEffect};

use core::f32::consts::{PI, TAU};

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    HandleShape, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F, frame_time_to_key,
    hash_2d, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
    sanitize_f32,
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

        #[cfg(feature = "gpu")]
        bulldog_gpu::gaussian_approx_blur_gpu_or_cpu(
            src,
            output,
            radius_px,
            ctx.backend,
            ctx.abort,
            pool,
        )?;
        #[cfg(not(feature = "gpu"))]
        {
            let mut scratch = pool.acquire(src.width(), src.height())?;
            let res = gaussian_approx_blur(src, output, &mut scratch, radius_px, ctx.abort);
            pool.release(scratch);
            res?;
        }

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

/// OpenFX identifier for the Continuus Color Matte effect.
pub const COLOR_MATTE_ID: &str = "br.com.bulldog.complements.continuus.color_matte";

const DEFAULT_KEY_COLOR: [f64; 4] = [0.0, 0.8, 0.15, 1.0];

#[inline]
fn linear_chromaticity(rgb: Rgba32F) -> [f32; 3] {
    let r = rgb.r.max(0.0);
    let g = rgb.g.max(0.0);
    let b = rgb.b.max(0.0);
    let sum = r + g + b;
    if !sum.is_finite() || sum <= 1e-4 {
        [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]
    } else {
        [r / sum, g / sum, b / sum]
    }
}

/// Linear-light chromaticity color keyer with luminance-preserving spill suppression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatte {
    key_chrom: [f32; 3],
    key_chroma_lin: [f32; 3],
    key_chroma_norm2: f32,
    tolerance: f32,
    softness: f32,
    despill: f32,
    invert: bool,
}

impl ColorMatte {
    /// Reads the color keyer configuration from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let [kr, kg, kb, _] = params.get_rgba("key_color", DEFAULT_KEY_COLOR);
        let key_px = Rgba32F::new(kr, kg, kb, 1.0);
        let key_chrom = linear_chromaticity(key_px);
        let ky = key_px.luma_rec709();
        let key_chroma_lin = [kr - ky, kg - ky, kb - ky];
        let key_chroma_norm2 = key_chroma_lin[0] * key_chroma_lin[0]
            + key_chroma_lin[1] * key_chroma_lin[1]
            + key_chroma_lin[2] * key_chroma_lin[2];

        Self {
            key_chrom,
            key_chroma_lin,
            key_chroma_norm2,
            tolerance: params.get_double("tolerance", 0.18, 0.0, 0.8) as f32,
            softness: params.get_double("softness", 0.08, 0.0, 0.5) as f32,
            despill: params.get_double("despill", 0.5, 0.0, 1.0) as f32,
            invert: params.get_bool("invert", false),
        }
    }

    /// Returns `true` when the configuration cannot modify any pixel.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.tolerance <= 1e-6 && self.softness <= 1e-6 && self.despill <= 1e-6 && !self.invert
    }

    /// Keys and optionally despills one straight-alpha linear pixel.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F) -> Rgba32F {
        let p = px.sanitized();
        if p.a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        if self.is_neutral() {
            return p;
        }

        let chrom = linear_chromaticity(p);
        let dr_c = chrom[0] - self.key_chrom[0];
        let dg_c = chrom[1] - self.key_chrom[1];
        let db_c = chrom[2] - self.key_chrom[2];
        // Scaled so distance between pure RGB primaries equals 1.0.
        let dist = ((dr_c * dr_c + dg_c * dg_c + db_c * db_c) * 0.5).sqrt();

        let keep = if self.softness <= 1e-6 {
            if dist > self.tolerance { 1.0 } else { 0.0 }
        } else {
            let t = safe_clamp_f32((dist - self.tolerance) / self.softness, 0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let keep = if self.invert { 1.0 - keep } else { keep };
        let out_a = p.a * keep;
        if out_a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }

        let (mut r, mut g, mut b) = (p.r.max(0.0), p.g.max(0.0), p.b.max(0.0));
        if self.despill > 1e-6 && self.key_chroma_norm2 > 1e-6 {
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let dr = r - luma;
            let dg = g - luma;
            let db = b - luma;
            let [kr, kg, kb] = self.key_chroma_lin;
            let proj = (dr * kr + dg * kg + db * kb) / self.key_chroma_norm2;
            if proj.is_finite() && proj > 0.0 {
                let amt = self.despill * proj;
                r = sanitize_f32(r - amt * kr, 0.0).max(0.0);
                g = sanitize_f32(g - amt * kg, 0.0).max(0.0);
                b = sanitize_f32(b - amt * kb, 0.0).max(0.0);
            }
        }

        Rgba32F::new(
            sanitize_f32(r, 0.0).max(0.0),
            sanitize_f32(g, 0.0).max(0.0),
            sanitize_f32(b, 0.0).max(0.0),
            safe_clamp_f32(out_a, 0.0, 1.0),
        )
    }
}

/// Color-screen matte extractor with soft edge roll-off and linear spill suppression.
#[derive(Debug, Default)]
pub struct ColorMatteEffect;

impl EffectPlugin for ColorMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: COLOR_MATTE_ID.to_owned(),
            label: "Bulldog Color Matte".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Linear-light chromaticity keying with adjustable range, soft matte edge, and luminance-preserving spill suppression.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::rgba(
                    "key_color",
                    "Key Color",
                    "Backing screen color to make transparent",
                    DEFAULT_KEY_COLOR,
                ),
                ParamDescriptor::double(
                    "tolerance",
                    "Tolerance",
                    "Chroma distance within which pixels become fully transparent",
                    0.18,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Width of the soft alpha ramp beyond the tolerance radius",
                    0.08,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "despill",
                    "Spill Suppression",
                    "Strength of key-color cast removal on kept edges",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert",
                    "Keep the selected color instead of removing it",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        ColorMatte::from_params(params)
            .is_neutral()
            .then_some(IdentityClip::Source)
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
        let keyer = ColorMatte::from_params(params);
        let width = src.width();
        output.resize_clear(width, src.height())?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = keyer.apply(*s);
                }
            }
        })
    }
}

/// OpenFX identifier for the Continuus Detail Sharpen effect.
pub const DETAIL_SHARPEN_ID: &str = "br.com.bulldog.complements.continuus.detail_sharpen";

/// Applies a dead-zone unsharp delta to one straight-alpha linear pixel against its blurred sample.
#[inline]
#[must_use]
pub fn sharpen_pixel(
    src: Rgba32F,
    blurred: Rgba32F,
    amount: f32,
    threshold: f32,
    luma_only: bool,
) -> Rgba32F {
    let s = src.sanitized();
    if s.a <= 1e-6 {
        return Rgba32F::TRANSPARENT;
    }
    let b = blurred.sanitized();
    let dead_zone = |d: f32| {
        let mag = (d.abs() - threshold).max(0.0);
        if d >= 0.0 { mag } else { -mag }
    };

    if luma_only {
        let delta = dead_zone(s.luma_rec709() - b.luma_rec709()) * amount;
        Rgba32F::new(
            sanitize_f32(s.r + delta, 0.0).max(0.0),
            sanitize_f32(s.g + delta, 0.0).max(0.0),
            sanitize_f32(s.b + delta, 0.0).max(0.0),
            s.a,
        )
    } else {
        Rgba32F::new(
            sanitize_f32(s.r + dead_zone(s.r - b.r) * amount, 0.0).max(0.0),
            sanitize_f32(s.g + dead_zone(s.g - b.g) * amount, 0.0).max(0.0),
            sanitize_f32(s.b + dead_zone(s.b - b.b) * amount, 0.0).max(0.0),
            s.a,
        )
    }
}

/// Resolution-independent linear-light unsharp detail enhancer with luminance threshold.
#[derive(Debug, Default)]
pub struct DetailSharpenEffect;

impl EffectPlugin for DetailSharpenEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DETAIL_SHARPEN_ID.to_owned(),
            label: "Bulldog Detail Sharpen".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Linear-light edge detail enhancer using Gaussian unsharp masking with luminance dead-zone threshold.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "amount",
                    "Amount",
                    "Edge contrast gain (0 = off)",
                    0.75,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Radius",
                    "Detail scale normalized to the shorter frame dimension",
                    0.004,
                    0.0,
                    0.05,
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Minimum edge difference required before sharpening (suppresses noise)",
                    0.02,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::boolean(
                    "luma_only",
                    "Luminance Only",
                    "Apply sharpening along Rec.709 luminance to prevent color fringing",
                    true,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let amount = params.get_double("amount", 0.75, 0.0, 4.0);
        let radius = params.get_double("radius", 0.004, 0.0, 0.05);
        (amount <= 1e-6 || radius <= 1e-6).then_some(IdentityClip::Source)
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
        let amount = params.get_double("amount", 0.75, 0.0, 4.0) as f32;
        let radius_norm = params.get_double("radius", 0.004, 0.0, 0.05);
        let threshold = params.get_double("threshold", 0.02, 0.0, 0.5) as f32;
        let luma_only = params.get_bool("luma_only", true);

        let width = src.width();
        let height = src.height();
        let radius_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        if amount <= 1e-6 || radius_px == 0 {
            return output.copy_from(src);
        }

        let mut blurred = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;
        let blur_res = gaussian_approx_blur(src, &mut blurred, &mut scratch, radius_px, ctx.abort);
        pool.release(scratch);
        if let Err(err) = blur_res {
            pool.release(blurred);
            return Err(err);
        }

        output.resize_clear(width, height)?;
        let src_pixels = src.pixels();
        let blur_pixels = blurred.pixels();
        let w_usize = width as usize;
        let res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let (Some(s_row), Some(b_row)) = (
                src_pixels.get(start..start + w_usize),
                blur_pixels.get(start..start + w_usize),
            ) {
                for ((s, b), o) in s_row.iter().zip(b_row.iter()).zip(out_row.iter_mut()) {
                    *o = sharpen_pixel(*s, *b, amount, threshold, luma_only);
                }
            }
        });
        pool.release(blurred);
        res
    }
}

/// OpenFX identifier for the Continuus Kinetic Blur effect.
pub const KINETIC_BLUR_ID: &str = "br.com.bulldog.complements.continuus.kinetic_blur";

/// Hard upper bound on multi-tap integration samples per pixel (§0.5).
pub const MAX_KINETIC_SAMPLES: usize = 64;

const KINETIC_MODES: [&str; 3] = ["Linear", "Zoom", "Spin"];
const KINETIC_EDGE_MODES: [&str; 2] = ["Clamp", "Transparent"];

/// Resolution-independent linear-light multi-tap motion blur (linear, radial zoom, and spin).
#[derive(Debug, Default)]
pub struct KineticBlurEffect;

impl EffectPlugin for KineticBlurEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: KINETIC_BLUR_ID.to_owned(),
            label: "Bulldog Kinetic Blur".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Resolution-independent linear-light multi-tap blur supporting linear streak, radial zoom, and rotational spin trajectories.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Trajectory",
                    "Blur path geometry (Linear streak, radial Zoom, or rotational Spin)",
                    0,
                    &KINETIC_MODES,
                ),
                ParamDescriptor::double(
                    "amount",
                    "Amount",
                    "Normalized blur span relative to frame size (0 = off)",
                    0.04,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Angle",
                    "Streak angle in degrees for Linear mode",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized anchor point for Zoom and Spin modes",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::int(
                    "samples",
                    "Samples",
                    "Number of linear taps averaged along the blur trajectory",
                    17,
                    3,
                    MAX_KINETIC_SAMPLES as i32,
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Mode",
                    "How samples outside the frame boundary are handled",
                    0,
                    &KINETIC_EDGE_MODES,
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let mode = params.get_choice("mode", 0, KINETIC_MODES.len());
        if mode == 0 {
            Some(OverlaySpec::new(
                vec![
                    OverlayHandle::new("center", "Origin")
                        .with_shape(HandleShape::Crosshair)
                        .with_color([0.18, 0.90, 1.0, 1.0]),
                    OverlayHandle::angle(
                        "angle_deg",
                        "Streak Angle",
                        Some("center"),
                        [0.5, 0.5],
                        0.20,
                        0.0,
                    )
                    .with_color([0.45, 0.92, 1.0, 1.0]),
                    OverlayHandle::radius(
                        "amount",
                        "Blur Span",
                        Some("center"),
                        [0.5, 0.5],
                        90.0,
                        1.0,
                    )
                    .with_color([1.0, 0.78, 0.22, 1.0]),
                ],
                Vec::new(),
                vec![OverlayGuide::SpanLine {
                    anchor_handle: Some(0),
                    anchor_fallback: [0.5, 0.5],
                    angle_param: Some("angle_deg".to_owned()),
                    angle_offset_deg: 0.0,
                    half_length: 0.32,
                    color: [0.45, 0.92, 1.0, 0.75],
                    dashed: true,
                }],
            ))
        } else {
            Some(OverlaySpec::new(
                vec![
                    OverlayHandle::new("center", "Blur Center")
                        .with_shape(HandleShape::Crosshair)
                        .with_color([0.18, 0.90, 1.0, 1.0]),
                    OverlayHandle::radius(
                        "amount",
                        "Blur Amount",
                        Some("center"),
                        [0.5, 0.5],
                        0.0,
                        1.0,
                    )
                    .with_color([1.0, 0.78, 0.22, 1.0]),
                ],
                Vec::new(),
                vec![OverlayGuide::Circle {
                    center_handle: Some(0),
                    center_fallback: [0.5, 0.5],
                    radius_param: "amount".to_owned(),
                    radius_scale: 1.0,
                    color: [1.0, 0.78, 0.22, 0.75],
                    dashed: true,
                }],
            ))
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("amount", 0.04, 0.0, 0.5) <= 1e-6).then_some(IdentityClip::Source)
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
        let mode = params.get_choice("mode", 0, KINETIC_MODES.len());
        let amount = params.get_double("amount", 0.04, 0.0, 0.5) as f32;
        let angle = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let samples = params.get_int("samples", 17, 3, MAX_KINETIC_SAMPLES as i32) as usize;
        let clamp_edge = params.get_choice("edge_mode", 0, KINETIC_EDGE_MODES.len()) == 0;

        if amount <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f);
        let inv_w = safe_div_f32(1.0, w_f, 1.0);
        let inv_h = safe_div_f32(1.0, h_f, 1.0);
        let aspect = safe_div_f32(w_f, h_f, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let inv_n = 1.0 / samples as f32;
        let denom = (samples.saturating_sub(1)).max(1) as f32;

        let (sin_a, cos_a) = angle.sin_cos();
        let lin_dx = cos_a * amount * safe_div_f32(min_dim, w_f, 1.0);
        let lin_dy = sin_a * amount * safe_div_f32(min_dim, h_f, 1.0);

        // Precompute per-tap factors and spin rotations once per frame (zero per-pixel trig).
        let mut t_table = [0.0_f32; MAX_KINETIC_SAMPLES];
        let mut spin_table = [(0.0_f32, 1.0_f32); MAX_KINETIC_SAMPLES];
        let spin_span = amount * TAU * 0.25;
        for k in 0..samples {
            let t = k as f32 / denom - 0.5;
            if let Some(slot) = t_table.get_mut(k) {
                *slot = t;
            }
            if let Some(slot) = spin_table.get_mut(k) {
                *slot = (t * spin_span).sin_cos();
            }
        }

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let (mut ar, mut ag, mut ab, mut aa) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);

                match mode {
                    1 => {
                        let ru = u - cx;
                        let rv = v - cy;
                        for &t in t_table.iter().take(samples) {
                            let scale = 1.0 + t * amount * 1.6;
                            let tap = src
                                .sample_bilinear(cx + ru * scale, cy + rv * scale, clamp_edge)
                                .premultiply();
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                    2 => {
                        let ix = (u - cx) * aspect;
                        let iy = v - cy;
                        for &(st, ct) in spin_table.iter().take(samples) {
                            let rx = ix * ct - iy * st;
                            let ry = ix * st + iy * ct;
                            let tap = src
                                .sample_bilinear(cx + rx * inv_aspect, cy + ry, clamp_edge)
                                .premultiply();
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                    _ => {
                        for &t in t_table.iter().take(samples) {
                            let tap = src
                                .sample_bilinear(u + t * lin_dx, v + t * lin_dy, clamp_edge)
                                .premultiply();
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                }

                *o = Rgba32F::new(ar * inv_n, ag * inv_n, ab * inv_n, aa * inv_n).unpremultiply();
            }
        })
    }
}

/// OpenFX identifier for the Continuus Deband Dither gradient smoothing utility.
pub const DEBAND_DITHER_ID: &str = "br.com.bulldog.complements.continuus.deband_dither";

#[inline]
fn interleaved_gradient_noise(x: f32, y: f32) -> f32 {
    let dot = 0.067_110_56 * x + 0.005_837_15 * y;
    (52.982_918 * dot.fract()).fract()
}

/// Adaptive gradient debanding via threshold-gated symmetric multi-ring sampling
/// paired with deterministic Interleaved Gradient Noise triangular dithering.
#[derive(Debug, Default)]
pub struct DebandDitherEffect;

impl EffectPlugin for DebandDitherEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DEBAND_DITHER_ID.to_owned(),
            label: "Bulldog Deband Dither".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Removes quantization banding in smooth gradients using threshold-gated symmetric sampling and Interleaved Gradient Noise dithering.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Band Threshold",
                    "Maximum linear channel difference smoothed as banding (preserves sharper edges)",
                    0.035,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Search Radius",
                    "Normalized debanding search radius relative to the shorter frame dimension",
                    0.03,
                    0.002,
                    0.15,
                ),
                ParamDescriptor::int(
                    "iterations",
                    "Rings",
                    "Number of progressive symmetric sampling rings per pixel",
                    2,
                    1,
                    4,
                ),
                ParamDescriptor::double(
                    "dither",
                    "Dither Strength",
                    "Amplitude of zero-mean triangular Interleaved Gradient Noise dithering",
                    0.004,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::boolean(
                    "animate_noise",
                    "Animate Pattern",
                    "Varies deterministic sampling angles and dither phase across frames",
                    true,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and debanded output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let threshold = params.get_double("threshold", 0.035, 0.0, 0.25);
        let dither = params.get_double("dither", 0.004, 0.0, 0.04);
        if mix <= 1e-6 || (threshold <= 1e-6 && dither <= 1e-6) {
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
        if self.is_identity(params, ctx.frame_time).is_some() {
            return output.copy_from(src);
        }

        let threshold = params.get_double("threshold", 0.035, 0.0, 0.25) as f32;
        let radius_norm = params.get_double("radius", 0.03, 0.002, 0.15);
        let iterations = params.get_int("iterations", 2, 1, 4) as usize;
        let dither = params.get_double("dither", 0.004, 0.0, 0.04) as f32;
        let animate = params.get_bool("animate_noise", true);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let radius_px =
            normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX) as f32;
        let frame_key = if animate {
            frame_time_to_key(ctx.frame_time)
        } else {
            0u64
        };
        let phase_x = ((frame_key & 0xFF) as f32) * 5.588_238;
        let phase_y = (((frame_key >> 8) & 0xFF) as f32) * 5.588_238;
        let inv_iters = 1.0 / iterations as f32;
        let inv_thresh = safe_div_f32(1.0, threshold, 0.0);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let yi = y as i32;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }

                let xi = x as i32;
                let mut r = clean.r;
                let mut g = clean.g;
                let mut b = clean.b;

                if threshold > 1e-6 && radius_px >= 1.0 {
                    for iter in 0..iterations {
                        let seed_a = (iter as u64 + 1).wrapping_mul(0x9e37);
                        let seed_r = (iter as u64 + 1).wrapping_mul(0x517c);
                        let ang = hash_2d(xi, yi, frame_key, seed_a) * TAU;
                        let r_jit = 0.5 + 0.5 * hash_2d(xi, yi, frame_key, seed_r);
                        let dist = (radius_px * ((iter as f32 + r_jit) * inv_iters)).max(1.0);
                        let dx = (ang.cos() * dist).round() as i32;
                        let dy = (ang.sin() * dist).round() as i32;

                        let p0 =
                            src.get_pixel_clamped(xi.saturating_add(dx), yi.saturating_add(dy));
                        let p1 =
                            src.get_pixel_clamped(xi.saturating_sub(dx), yi.saturating_sub(dy));
                        let p2 =
                            src.get_pixel_clamped(xi.saturating_sub(dy), yi.saturating_add(dx));
                        let p3 =
                            src.get_pixel_clamped(xi.saturating_add(dy), yi.saturating_sub(dx));

                        // Skip ring if any neighbor has starkly different alpha (cutout boundary).
                        let alpha_span = (p0.a - clean.a)
                            .abs()
                            .max((p1.a - clean.a).abs())
                            .max((p2.a - clean.a).abs())
                            .max((p3.a - clean.a).abs());
                        if alpha_span > 0.05 {
                            continue;
                        }

                        let avg_r = 0.25 * (p0.r + p1.r + p2.r + p3.r);
                        let avg_g = 0.25 * (p0.g + p1.g + p2.g + p3.g);
                        let avg_b = 0.25 * (p0.b + p1.b + p2.b + p3.b);

                        let diff = (avg_r - r)
                            .abs()
                            .max((avg_g - g).abs())
                            .max((avg_b - b).abs());
                        let norm = diff * inv_thresh;
                        if norm < 1.0 {
                            let w = 1.0 - norm * norm;
                            r += (avg_r - r) * w;
                            g += (avg_g - g) * w;
                            b += (avg_b - b) * w;
                        }
                    }
                }

                if dither > 1e-6 {
                    let xf = x as f32 + phase_x;
                    let yf = y as f32 + phase_y;
                    let n1 = interleaved_gradient_noise(xf, yf);
                    let n2 = interleaved_gradient_noise(xf + 17.0, yf + 31.0);
                    let tri = (n1 - n2) * dither;
                    r = (r + tri).max(0.0);
                    g = (g + tri).max(0.0);
                    b = (b + tri).max(0.0);
                }

                let res = Rgba32F::new(
                    sanitize_f32(r, clean.r),
                    sanitize_f32(g, clean.g),
                    sanitize_f32(b, clean.b),
                    clean.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    res
                } else {
                    clean.lerp(res, mix)
                };
            }
        })
    }
}

/// OpenFX identifier for the Continuus Relief Emboss normal-map lighting effect.
pub const RELIEF_EMBOSS_ID: &str = "br.com.bulldog.complements.continuus.relief_emboss";

const RELIEF_MODES: [&str; 2] = ["Color Blend", "Metallic Relief"];
const DEFAULT_RELIEF_BASE: [f64; 4] = [0.5, 0.5, 0.5, 1.0];

/// Resolution-independent Sobel normal-map relief emboss with directional Lambert
/// diffuse and Blinn-Phong specular shading in linear light.
#[derive(Debug, Default)]
pub struct ReliefEmbossEffect;

impl EffectPlugin for ReliefEmbossEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: RELIEF_EMBOSS_ID.to_owned(),
            label: "Bulldog Relief Emboss".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Sobel normal-map relief emboss with directional Lambert diffuse and Blinn-Phong specular highlights in Color Blend or Metallic Relief mode.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "depth",
                    "Relief Depth",
                    "Height-field gradient scale controlling normal slope steepness",
                    3.0,
                    0.0,
                    15.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Bevel Scale",
                    "Normalized Sobel kernel step relative to shorter frame dimension",
                    0.0025,
                    0.0005,
                    0.025,
                ),
                ParamDescriptor::double(
                    "light_angle",
                    "Light Azimuth",
                    "Directional light azimuth in degrees (135 = top-left key light)",
                    135.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "elevation",
                    "Light Elevation",
                    "Directional light elevation angle above the surface plane in degrees",
                    42.0,
                    5.0,
                    85.0,
                ),
                ParamDescriptor::double(
                    "specular",
                    "Specular",
                    "Blinn-Phong specular glint intensity on lit relief ridges",
                    0.45,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::choice(
                    "mode",
                    "Surface Mode",
                    "Shade original clip colors (Color Blend) or render sculpted metallic relief",
                    0,
                    &RELIEF_MODES,
                ),
                ParamDescriptor::rgba(
                    "base_color",
                    "Relief Albedo",
                    "Linear surface color used in Metallic Relief mode",
                    DEFAULT_RELIEF_BASE,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and relief emboss (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let depth = params.get_double("depth", 3.0, 0.0, 15.0);
        let metallic = params.get_choice("mode", 0, RELIEF_MODES.len()) == 1;
        if mix <= 1e-6 || (!metallic && depth <= 1e-6) {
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
        if self.is_identity(params, ctx.frame_time).is_some() {
            return output.copy_from(src);
        }

        let depth = params.get_double("depth", 3.0, 0.0, 15.0) as f32;
        let radius_norm = params.get_double("radius", 0.0025, 0.0005, 0.025) as f32;
        let az_rad = (params.get_double("light_angle", 135.0, -180.0, 180.0) as f32).to_radians();
        let el_rad = (params.get_double("elevation", 42.0, 5.0, 85.0) as f32).to_radians();
        let specular = params.get_double("specular", 0.45, 0.0, 2.0) as f32;
        let metallic = params.get_choice("mode", 0, RELIEF_MODES.len()) == 1;
        let [br, bg, bb, _] = params.get_rgba("base_color", DEFAULT_RELIEF_BASE);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let ref_dim = width.min(height).max(1) as f32;
        let step_px = (radius_norm * ref_dim).max(1.0);
        let du = safe_div_f32(step_px, width.max(1) as f32, 0.0);
        let dv = safe_div_f32(step_px, height.max(1) as f32, 0.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Unit directional light vector L and Blinn-Phong half-vector H (view V = (0, 0, 1)).
        let cos_el = el_rad.cos();
        let lx = az_rad.cos() * cos_el;
        let ly = az_rad.sin() * cos_el;
        let lz = el_rad.sin();

        let hx = lx;
        let hy = ly;
        let hz = lz + 1.0;
        let h_len = (hx * hx + hy * hy + hz * hz).sqrt().max(1e-6);
        let (hx, hy, hz) = (hx / h_len, hy / h_len, hz / h_len);

        // Flat surface baseline diffuse so neutral areas in Color Blend stay at gain 1.0.
        let flat_ndotl = lz.max(0.1);
        let inv_flat = safe_div_f32(1.0, flat_ndotl, 1.0);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        let sample_height = |u: f32, v: f32| -> f32 {
            let p = src.sample_bilinear(u, v, true);
            p.luma_rec709().max(0.0) * p.a
        };

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;

                // 3x3 Sobel height-field gradient in linear luminance.
                let h_tl = sample_height(u - du, v + dv);
                let h_tc = sample_height(u, v + dv);
                let h_tr = sample_height(u + du, v + dv);
                let h_ml = sample_height(u - du, v);
                let h_mr = sample_height(u + du, v);
                let h_bl = sample_height(u - du, v - dv);
                let h_bc = sample_height(u, v - dv);
                let h_br = sample_height(u + du, v - dv);

                let gx = (h_tr + 2.0 * h_mr + h_br) - (h_tl + 2.0 * h_ml + h_bl);
                let gy = (h_tl + 2.0 * h_tc + h_tr) - (h_bl + 2.0 * h_bc + h_br);

                let nx = -gx * depth;
                let ny = -gy * depth;
                let nz = 1.0_f32;
                let n_len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                let (nx, ny, nz) = (nx / n_len, ny / n_len, nz / n_len);

                let ndotl = safe_clamp_f32(nx * lx + ny * ly + nz * lz, 0.0, 1.0);
                let ndoth = safe_clamp_f32(nx * hx + ny * hy + nz * hz, 0.0, 1.0);
                // Specular only lights angled relief slopes so flat regions don't wash out.
                let slope_mask = safe_clamp_f32((1.0 - nz) * 8.0, 0.0, 1.0);
                let spec = ndoth.powi(24) * specular * slope_mask;

                let shaded = if metallic {
                    let diff = 0.25 + 1.15 * ndotl;
                    Rgba32F::new(
                        sanitize_f32(br * diff + spec, 0.0).max(0.0),
                        sanitize_f32(bg * diff + spec, 0.0).max(0.0),
                        sanitize_f32(bb * diff + spec, 0.0).max(0.0),
                        clean.a,
                    )
                } else {
                    let rel_gain = safe_clamp_f32(ndotl * inv_flat, 0.15, 2.2);
                    Rgba32F::new(
                        sanitize_f32(clean.r * rel_gain + spec, 0.0).max(0.0),
                        sanitize_f32(clean.g * rel_gain + spec, 0.0).max(0.0),
                        sanitize_f32(clean.b * rel_gain + spec, 0.0).max(0.0),
                        clean.a,
                    )
                };

                *o = if mix >= 1.0 - 1e-6 {
                    shaded
                } else {
                    clean.lerp(shaded, mix)
                };
            }
        })
    }
}

/// OpenFX identifier for the Continuus Blur Dissolve optical transition.
pub const BLUR_DISSOLVE_ID: &str = "br.com.bulldog.complements.continuus.blur_dissolve";

/// Optical linear-light cross-dissolve transition with Gaussian defocus peaking at
/// `sin(pi * t)` and optional photographic exposure flash/dip curve.
#[derive(Debug, Default)]
pub struct BlurDissolveTransition;

impl EffectPlugin for BlurDissolveTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: BLUR_DISSOLVE_ID.to_owned(),
            label: "Bulldog Blur Dissolve".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Optical linear-light cross-dissolve with Gaussian defocus peaking at midpoint and optional exposure flash or dip.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from SourceFrom (0.0) to SourceTo (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "max_blur",
                    "Peak Blur Radius",
                    "Maximum normalized defocus radius at mid-transition",
                    0.06,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "blur_curve",
                    "Blur Envelope",
                    "Exponent shaping the sin(pi * t) defocus bell curve",
                    1.2,
                    0.4,
                    3.0,
                ),
                ParamDescriptor::double(
                    "exposure_peak",
                    "Midpoint Exposure (Stops)",
                    "Optional photographic exposure flash (+) or dip (-) peaking at midpoint",
                    0.0,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::boolean(
                    "smooth_dissolve",
                    "Smooth Cross-Fade",
                    "Uses cubic smoothstep easing for the outgoing/incoming cross-fade",
                    true,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0);
        if progress <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if progress >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let max_blur = params.get_double("max_blur", 0.06, 0.0, 0.25);
        let blur_curve = params.get_double("blur_curve", 1.2, 0.4, 3.0) as f32;
        let exposure_peak = params.get_double("exposure_peak", 0.0, -4.0, 4.0) as f32;
        let smooth_dissolve = params.get_bool("smooth_dissolve", true);

        let width = from_img.width();
        let height = from_img.height();
        let blend_t = if smooth_dissolve {
            progress * progress * (3.0 - 2.0 * progress)
        } else {
            progress
        };

        let bell = (progress * PI).sin().max(0.0);
        let blur_env = bell.powf(blur_curve);
        let radius_px = normalized_radius_to_pixels(
            max_blur * f64::from(blur_env),
            width,
            height,
            MAX_BLUR_RADIUS_PX,
        );
        let exp_gain = 2.0_f32.powf(exposure_peak * bell * bell);

        let mut mixed = pool.acquire(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let same_size = to_img.width() == width && to_img.height() == height;
        let from_pixels = from_img.pixels();
        let to_pixels = to_img.pixels();
        let w_usize = width as usize;

        let mix_res = render_rows_parallel(&mut mixed, ctx.abort, |y, row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(f_row) = from_pixels.get(start..start + w_usize) else {
                return;
            };
            if same_size && let Some(t_row) = to_pixels.get(start..start + w_usize) {
                for ((f_px, t_px), dst) in f_row.iter().zip(t_row.iter()).zip(row.iter_mut()) {
                    let blended = f_px
                        .sanitized()
                        .premultiply()
                        .lerp(t_px.sanitized().premultiply(), blend_t)
                        .unpremultiply();
                    *dst = Rgba32F::new(
                        sanitize_f32(blended.r * exp_gain, 0.0).max(0.0),
                        sanitize_f32(blended.g * exp_gain, 0.0).max(0.0),
                        sanitize_f32(blended.b * exp_gain, 0.0).max(0.0),
                        blended.a,
                    );
                }
            } else {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, (f_px, dst)) in f_row.iter().zip(row.iter_mut()).enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    let t_px = to_img.sample_bilinear(u, v, true);
                    let blended = f_px
                        .sanitized()
                        .premultiply()
                        .lerp(t_px.sanitized().premultiply(), blend_t)
                        .unpremultiply();
                    *dst = Rgba32F::new(
                        sanitize_f32(blended.r * exp_gain, 0.0).max(0.0),
                        sanitize_f32(blended.g * exp_gain, 0.0).max(0.0),
                        sanitize_f32(blended.b * exp_gain, 0.0).max(0.0),
                        blended.a,
                    );
                }
            }
        });
        if let Err(err) = mix_res {
            pool.release(mixed);
            return Err(err);
        }

        if radius_px == 0 {
            let res = output.copy_from(&mixed);
            pool.release(mixed);
            return res;
        }

        let mut scratch = match pool.acquire(width, height) {
            Ok(buf) => buf,
            Err(err) => {
                pool.release(mixed);
                return Err(err);
            }
        };
        let blur_res = gaussian_approx_blur(&mixed, output, &mut scratch, radius_px, ctx.abort);
        pool.release(scratch);
        pool.release(mixed);
        blur_res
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
    vec![
        Box::new(SoftBlurEffect),
        Box::new(BrightnessMatteEffect),
        Box::new(ColorMatteEffect),
        Box::new(DetailSharpenEffect),
        Box::new(KineticBlurEffect),
        Box::new(DebandDitherEffect),
        Box::new(ReliefEmbossEffect),
        Box::new(BlurDissolveTransition),
        Box::new(LightWrapEffect),
        Box::new(DisplacementMapEffect),
        Box::new(MatteRefineEffect),
        Box::new(MotionTrailsEffect),
        Box::new(RgbTimeShiftEffect),
        Box::new(FramePosterizeEffect),
        Box::new(FlickerStabilizeEffect),
        Box::new(DifferenceMatteEffect),
        Box::new(ChannelBlurEffect),
        Box::new(MedianCleanEffect),
        Box::new(PainterlyWashEffect),
        Box::new(SpillSuppressEffect),
        Box::new(FlashRemoveEffect),
        Box::new(FrameBlendEffect),
    ]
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
    (
        CONTINUUS_COLOR_MATTE,
        c"br.com.bulldog.complements.continuus.color_matte",
        1,
        0,
        || Box::new(ColorMatteEffect)
    ),
    (
        CONTINUUS_DETAIL_SHARPEN,
        c"br.com.bulldog.complements.continuus.detail_sharpen",
        1,
        0,
        || Box::new(DetailSharpenEffect)
    ),
    (
        CONTINUUS_KINETIC_BLUR,
        c"br.com.bulldog.complements.continuus.kinetic_blur",
        1,
        0,
        || Box::new(KineticBlurEffect)
    ),
    (
        CONTINUUS_DEBAND_DITHER,
        c"br.com.bulldog.complements.continuus.deband_dither",
        1,
        0,
        || Box::new(DebandDitherEffect)
    ),
    (
        CONTINUUS_RELIEF_EMBOSS,
        c"br.com.bulldog.complements.continuus.relief_emboss",
        1,
        0,
        || Box::new(ReliefEmbossEffect)
    ),
    (
        CONTINUUS_BLUR_DISSOLVE,
        c"br.com.bulldog.complements.continuus.blur_dissolve",
        1,
        0,
        || Box::new(BlurDissolveTransition)
    ),
    (
        CONTINUUS_LIGHT_WRAP,
        c"br.com.bulldog.complements.continuus.light_wrap",
        1,
        0,
        || Box::new(LightWrapEffect)
    ),
    (
        CONTINUUS_DISPLACEMENT_MAP,
        c"br.com.bulldog.complements.continuus.displacement_map",
        1,
        0,
        || Box::new(DisplacementMapEffect)
    ),
    (
        CONTINUUS_MATTE_REFINE,
        c"br.com.bulldog.complements.continuus.matte_refine",
        1,
        0,
        || Box::new(MatteRefineEffect)
    ),
    (
        CONTINUUS_MOTION_TRAILS,
        c"br.com.bulldog.complements.continuus.motion_trails",
        1,
        0,
        || Box::new(MotionTrailsEffect)
    ),
    (
        CONTINUUS_RGB_TIME_SHIFT,
        c"br.com.bulldog.complements.continuus.rgb_time_shift",
        1,
        0,
        || Box::new(RgbTimeShiftEffect)
    ),
    (
        CONTINUUS_FRAME_POSTERIZE,
        c"br.com.bulldog.complements.continuus.frame_posterize",
        1,
        0,
        || Box::new(FramePosterizeEffect)
    ),
    (
        CONTINUUS_FLICKER_STABILIZE,
        c"br.com.bulldog.complements.continuus.flicker_stabilize",
        1,
        0,
        || Box::new(FlickerStabilizeEffect)
    ),
    (
        CONTINUUS_DIFFERENCE_MATTE,
        c"br.com.bulldog.complements.continuus.difference_matte",
        1,
        0,
        || Box::new(DifferenceMatteEffect)
    ),
    (
        CONTINUUS_CHANNEL_BLUR,
        c"br.com.bulldog.complements.continuus.channel_blur",
        1,
        0,
        || Box::new(ChannelBlurEffect)
    ),
    (
        CONTINUUS_MEDIAN_CLEAN,
        c"br.com.bulldog.complements.continuus.median_clean",
        1,
        0,
        || Box::new(MedianCleanEffect)
    ),
    (
        CONTINUUS_PAINTERLY_WASH,
        c"br.com.bulldog.complements.continuus.painterly_wash",
        1,
        0,
        || Box::new(PainterlyWashEffect)
    ),
    (
        CONTINUUS_SPILL_SUPPRESS,
        c"br.com.bulldog.complements.continuus.spill_suppress",
        1,
        0,
        || Box::new(SpillSuppressEffect)
    ),
    (
        CONTINUUS_FLASH_REMOVE,
        c"br.com.bulldog.complements.continuus.flash_remove",
        1,
        0,
        || Box::new(FlashRemoveEffect)
    ),
    (
        CONTINUUS_FRAME_BLEND,
        c"br.com.bulldog.complements.continuus.frame_blend",
        1,
        0,
        || Box::new(FrameBlendEffect)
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
        assert_eq!(ofx_plugin_count(), 22);
        for idx in 0..22 {
            assert!(!ofx_plugin(idx).is_null());
        }
        assert!(ofx_plugin(-1).is_null());
        assert!(ofx_plugin(22).is_null());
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

    #[test]
    fn color_matte_keys_green_screen_and_despills_without_shifting_skin() {
        let mut params = ParamSet::defaults_from(&ColorMatteEffect.descriptor().params);
        params.insert("key_color", ParamValue::Rgba([0.0, 1.0, 0.0, 1.0]));
        params.insert("tolerance", ParamValue::Double(0.18));
        params.insert("softness", ParamValue::Double(0.08));
        params.insert("despill", ParamValue::Double(1.0));
        let keyer = ColorMatte::from_params(&params);

        // Pure green and darker shaded green are keyed out.
        assert_eq!(
            keyer.apply(Rgba32F::new(0.0, 1.0, 0.0, 1.0)),
            Rgba32F::TRANSPARENT
        );
        assert_eq!(
            keyer.apply(Rgba32F::new(0.02, 0.35, 0.03, 1.0)),
            Rgba32F::TRANSPARENT
        );

        // Warm skin tone stays opaque and untouched by green despill.
        let skin = Rgba32F::new(0.75, 0.35, 0.25, 1.0);
        let kept_skin = keyer.apply(skin);
        assert!((kept_skin.a - 1.0).abs() < 1e-6);
        assert!((kept_skin.r - skin.r).abs() < 1e-6 && (kept_skin.g - skin.g).abs() < 1e-6);

        // Greyish pixel with green spill is neutralized while keeping Rec.709 luma.
        let spill = Rgba32F::new(0.3, 0.55, 0.3, 1.0);
        let clean = keyer.apply(spill);
        assert!((clean.a - 1.0).abs() < 1e-6);
        assert!((clean.g - clean.r).abs() < 1e-4 && (clean.g - clean.b).abs() < 1e-4);
        assert!((clean.luma_rec709() - spill.luma_rec709()).abs() < 1e-4);

        // Invert keeps the green screen and drops skin.
        params.insert("invert", ParamValue::Bool(true));
        let inv = ColorMatte::from_params(&params);
        assert!((inv.apply(Rgba32F::new(0.0, 1.0, 0.0, 1.0)).a - 1.0).abs() < 1e-6);
        assert_eq!(inv.apply(skin), Rgba32F::TRANSPARENT);
    }

    #[test]
    fn color_matte_identity_and_hostile_pixels() {
        let mut params = ParamSet::defaults_from(&ColorMatteEffect.descriptor().params);
        assert_eq!(ColorMatteEffect.is_identity(&params, 0.0), None);
        params.insert("tolerance", ParamValue::Double(0.0));
        params.insert("softness", ParamValue::Double(0.0));
        params.insert("despill", ParamValue::Double(0.0));
        assert_eq!(
            ColorMatteEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let active = ColorMatte::from_params(&ParamSet::defaults_from(
            &ColorMatteEffect.descriptor().params,
        ));
        for px in [
            Rgba32F::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0),
            Rgba32F::new(f32::MAX, 0.5, 0.0, 1.0),
            Rgba32F::new(0.0, 1.0, 0.0, 0.0),
        ] {
            let out = active.apply(px);
            for c in [out.r, out.g, out.b, out.a] {
                assert!(c.is_finite() && c >= 0.0, "{out:?}");
            }
        }
    }

    #[test]
    fn detail_sharpen_boosts_edges_respects_threshold_and_identity() {
        use bulldog_core::{BackendKind, NeverAbort, RectI};

        let mut params = ParamSet::defaults_from(&DetailSharpenEffect.descriptor().params);
        assert_eq!(DetailSharpenEffect.is_identity(&params, 0.0), None);
        params.insert("amount", ParamValue::Double(0.0));
        assert_eq!(
            DetailSharpenEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        // Step edge at x = 12: left = 0.2, right = 0.8.
        for y in 0..24u32 {
            for x in 0..24u32 {
                let v = if x < 12 { 0.2 } else { 0.8 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }
        let mut active = ParamSet::defaults_from(&DetailSharpenEffect.descriptor().params);
        active.insert("amount", ParamValue::Double(1.5));
        active.insert("radius", ParamValue::Double(0.05));
        active.insert("threshold", ParamValue::Double(0.01));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        DetailSharpenEffect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Dark side right of edge drops below 0.2, bright side rises above 0.8.
        assert!(out.get_pixel(11, 12).unwrap().r < 0.15);
        assert!(out.get_pixel(12, 12).unwrap().r > 0.85);
        // Flat interior far from edge stays unchanged.
        assert!((out.get_pixel(2, 12).unwrap().r - 0.2).abs() < 1e-4);

        // Threshold suppresses tiny differences.
        let subtle = sharpen_pixel(
            Rgba32F::new(0.51, 0.51, 0.51, 1.0),
            Rgba32F::new(0.50, 0.50, 0.50, 1.0),
            2.0,
            0.05,
            true,
        );
        assert!((subtle.r - 0.51).abs() < 1e-6);
    }

    #[test]
    fn kinetic_blur_smears_linear_zoom_and_spin_and_respects_identity() {
        use bulldog_core::{BackendKind, NeverAbort, RectI};

        let effect = KineticBlurEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("amount", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(33, 33).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);
        // Bright 3x3 impulse centered at (24, 16) — to the right of frame center (16, 16).
        for y in 15..=17u32 {
            for x in 23..=25u32 {
                src.set_pixel(x, y, Rgba32F::WHITE);
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 33, 33),
            rod: RectD::new(0.0, 0.0, 33.0, 33.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        // Linear horizontal (0 deg): spreads horizontally onto x=27 while y=19 stays dark.
        let mut lin = ParamSet::defaults_from(&effect.descriptor().params);
        lin.insert("mode", ParamValue::Choice(0));
        lin.insert("amount", ParamValue::Double(0.25));
        lin.insert("angle_deg", ParamValue::Double(0.0));
        effect
            .render(&inputs, &mut out, &lin, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(27, 16).unwrap().r > 0.1);
        assert!(out.get_pixel(24, 20).unwrap().r < 1e-4);

        // Zoom from center (0.5, 0.5): smears radially along X at (27, 16).
        let mut zoom = lin.clone();
        zoom.insert("mode", ParamValue::Choice(1));
        zoom.insert("amount", ParamValue::Double(0.4));
        effect
            .render(&inputs, &mut out, &zoom, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(27, 16).unwrap().r > 0.05);

        // Spin around center (0.5, 0.5): smears tangentially along Y at (24, 19).
        let mut spin = lin;
        spin.insert("mode", ParamValue::Choice(2));
        spin.insert("amount", ParamValue::Double(0.35));
        effect
            .render(&inputs, &mut out, &spin, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(24, 19).unwrap().r > 0.05);
    }

    #[test]
    fn deband_dither_smooths_shallow_bands_preserves_strong_edges_and_respects_identity() {
        use bulldog_core::{BackendKind, NeverAbort, RectI};

        assert!(validate_suite(&suite_descriptors()).is_ok());
        let effect = DebandDitherEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        // 48x16 image: shallow 0.02 step band at x = 16, sharp 0.60 edge at x = 32.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 16).unwrap();
        for y in 0..16u32 {
            for x in 0..48u32 {
                let v = if x < 16 {
                    0.20
                } else if x < 32 {
                    0.22
                } else {
                    0.82
                };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("threshold", ParamValue::Double(0.05));
        p.insert("radius", ParamValue::Double(0.15));
        p.insert("iterations", ParamValue::Int(4));
        p.insert("dither", ParamValue::Double(0.0));
        p.insert("animate_noise", ParamValue::Bool(false));

        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 16),
            rod: RectD::new(0.0, 0.0, 48.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // Mean step across the shallow banding seam (x=15 -> 16) drops noticeably.
        let avg_band_step: f32 = (2..14u32)
            .map(|y| (out.get_pixel(16, y).unwrap().r - out.get_pixel(15, y).unwrap().r).abs())
            .sum::<f32>()
            / 12.0;
        assert!(
            avg_band_step < 0.015,
            "shallow band seam should smooth below 0.015: {avg_band_step}"
        );

        // Strong edge at x=31 -> 32 stays sharp (> 0.55).
        let avg_sharp_edge: f32 = (2..14u32)
            .map(|y| (out.get_pixel(32, y).unwrap().r - out.get_pixel(31, y).unwrap().r).abs())
            .sum::<f32>()
            / 12.0;
        assert!(
            avg_sharp_edge > 0.55,
            "strong edge should stay crisp: {avg_sharp_edge}"
        );
    }

    #[test]
    fn relief_emboss_lights_opposing_bevels_asymmetrically_and_respects_identity() {
        use bulldog_core::{BackendKind, NeverAbort, RectI};

        assert!(validate_suite(&suite_descriptors()).is_ok());
        let effect = ReliefEmbossEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("depth", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        // Raised bright square centered in a 32x32 frame.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.2, 0.2, 0.2, 1.0));
        for y in 10..=22u32 {
            for x in 10..=22u32 {
                src.set_pixel(x, y, Rgba32F::new(0.8, 0.8, 0.8, 1.0));
            }
        }

        // Light from left (180 deg): left raised wall (x=10) catches light, right wall (x=22) is shaded.
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("mode", ParamValue::Choice(1)); // Metallic Relief
        p.insert("light_angle", ParamValue::Double(180.0));
        p.insert("depth", ParamValue::Double(6.0));
        p.insert("specular", ParamValue::Double(0.8));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        let lit_wall = out.get_pixel(10, 16).unwrap().r;
        let shaded_wall = out.get_pixel(22, 16).unwrap().r;
        assert!(
            lit_wall > shaded_wall + 0.25,
            "left bevel should catch light brighter than right bevel: lit={lit_wall} shaded={shaded_wall}"
        );
    }

    #[test]
    fn blur_dissolve_blurs_at_midpoint_boosts_exposure_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectI};

        assert!(validate_suite(&suite_descriptors()).is_ok());
        let effect = BlurDissolveTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        // Sharp split edge on SourceFrom & SourceTo: mid-transition blur must soften the step.
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 16).unwrap();
        let mut to = pool.acquire(32, 16).unwrap();
        for y in 0..16u32 {
            for x in 0..32u32 {
                let f_px = if x < 16 {
                    Rgba32F::new(1.0, 0.0, 0.0, 1.0)
                } else {
                    Rgba32F::new(0.0, 0.0, 0.0, 1.0)
                };
                let t_px = if x < 16 {
                    Rgba32F::new(0.0, 0.0, 0.0, 1.0)
                } else {
                    Rgba32F::new(0.0, 0.0, 1.0, 1.0)
                };
                from.set_pixel(x, y, f_px);
                to.set_pixel(x, y, t_px);
            }
        }

        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 16),
            rod: RectD::new(0.0, 0.0, 32.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };

        p.insert("Transition", ParamValue::Double(0.5));
        p.insert("max_blur", ParamValue::Double(0.2));
        let mut out_neutral = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_neutral, &p, &ctx, &mut pool)
            .unwrap();

        // Across the center boundary (x=16), blurred red bleeds right and blurred blue bleeds left.
        let mid_right = out_neutral.get_pixel(17, 8).unwrap();
        assert!(
            mid_right.r > 0.05 && mid_right.b > 0.25,
            "expected blurred cross-bleed at midpoint: {mid_right:?}"
        );

        // Positive exposure_peak (+1.0 stop) doubles linear brightness at t=0.5.
        let mut flash_p = p.clone();
        flash_p.insert("exposure_peak", ParamValue::Double(1.0));
        let mut out_flash = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_flash, &flash_p, &ctx, &mut pool)
            .unwrap();
        assert!(
            (out_flash.get_pixel(17, 8).unwrap().b - mid_right.b * 2.0).abs() < 1e-3,
            "midpoint +1 stop exposure should double linear value"
        );
    }
}
