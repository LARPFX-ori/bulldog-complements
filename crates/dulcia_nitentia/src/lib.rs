//! **Bulldog Dulcia Nitentia** — Color grading, film emulation, optical vignette, and grain suite.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod aerial_dehaze;
pub mod broadcast_safe;
pub mod channel_mixer;
pub mod cube_lut;
pub mod film_gate;
pub mod film_grain;
pub mod temporal_denoise;
pub mod vintage_stock;
pub mod warm_cool_balance;
pub use aerial_dehaze::{AERIAL_DEHAZE_ID, AerialDehazeEffect};
pub use broadcast_safe::{BROADCAST_SAFE_ID, BroadcastSafeEffect};
pub use channel_mixer::{CHANNEL_MIXER_ID, ChannelMixerEffect};
pub use cube_lut::{CUBE_LUT_ID, CubeLut, CubeLutEffect, CubeLutError};
pub use film_gate::{FILM_GATE_ID, FilmGateEffect};
pub use film_grain::{FILM_GRAIN_ID, FilmGrainEffect};
pub use temporal_denoise::{TEMPORAL_DENOISE_ID, TemporalDenoiseEffect};
pub use vintage_stock::{VINTAGE_STOCK_ID, VintageStockEffect};
pub use warm_cool_balance::{WARM_COOL_BALANCE_ID, WarmCoolBalanceEffect};

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    HandleShape, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F, frame_time_to_key,
    hash_2d_signed, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Optical Vignette & Grain effect.
pub const OPTICAL_VIGNETTE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.optical_vignette";

/// Resolution-independent optical lens vignette combined with deterministic film grain.
#[derive(Debug, Default)]
pub struct OpticalVignetteEffect;

impl EffectPlugin for OpticalVignetteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: OPTICAL_VIGNETTE_ID.to_owned(),
            label: "Bulldog Optical Vignette".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Natural optical cosine-fourth vignette and deterministic temporal film grain in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "strength",
                    "Vignette Strength",
                    "Edge light falloff amount",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Transition softness from center to corners",
                    0.5,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::double(
                    "grain",
                    "Film Grain",
                    "Deterministic luminance-weighted film grain intensity",
                    0.02,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic random seed for grain pattern",
                    42,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let strength = params.get_double("strength", 0.35, 0.0, 1.0);
        let grain = params.get_double("grain", 0.02, 0.0, 0.25);
        if strength <= 1e-6 && grain <= 1e-6 {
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
        let strength = params.get_double("strength", 0.35, 0.0, 1.0) as f32;
        let softness = params.get_double("softness", 0.5, 0.05, 1.0) as f32;
        let grain = params.get_double("grain", 0.02, 0.0, 0.25) as f32;
        let seed = params.get_int("seed", 42, 0, 999_999) as u64;
        let frame_key = frame_time_to_key(ctx.frame_time);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let ny = ((y as f32 + 0.5) * inv_h) * 2.0 - 1.0;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let nx = (((x as f32 + 0.5) * inv_w) * 2.0 - 1.0) * aspect.min(1.5);
                    let r2 = nx * nx + ny * ny;
                    // Optical cos^4-inspired radial attenuation
                    let angle = (r2.sqrt() * (1.25 - 0.65 * softness)).min(1.2);
                    let cos_a = angle.cos();
                    let cos4 = cos_a * cos_a * cos_a * cos_a;
                    let vig = 1.0 - strength * (1.0 - cos4);

                    let mut r = s.r * vig;
                    let mut g = s.g * vig;
                    let mut b = s.b * vig;

                    if grain > 1e-6 && s.a > 1e-6 {
                        // Midtone-peaked deterministic grain
                        let luma = safe_clamp_f32(s.luma_rec709(), 0.0, 1.0);
                        let envelope = 4.0 * luma * (1.0 - luma) + 0.15;
                        let n =
                            hash_2d_signed(x as i32, y as i32, frame_key, seed) * grain * envelope;
                        r = (r + n).max(0.0);
                        g = (g + n).max(0.0);
                        b = (b + n).max(0.0);
                    }

                    *o = Rgba32F::new(r, g, b, s.a);
                }
            }
        })
    }
}

/// OpenFX identifier for the Dulcia Nitentia Tone Wheels (ASC CDL slope/offset/power) effect.
pub const CDL_GRADE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.cdl_grade";

/// Per-channel ASC CDL transfer: slope, offset and power.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CdlChannel {
    /// Multiplier applied first.
    pub slope: f32,
    /// Additive shift applied after the slope.
    pub offset: f32,
    /// Exponent applied last.
    pub power: f32,
}

impl CdlChannel {
    /// Neutral transfer that leaves the channel untouched.
    pub const NEUTRAL: Self = Self {
        slope: 1.0,
        offset: 0.0,
        power: 1.0,
    };

    /// Applies `max(x·slope + offset, 0)^power`. Values above 1.0 are kept (HDR).
    #[inline]
    #[must_use]
    pub fn apply(self, x: f32) -> f32 {
        let v = (x * self.slope + self.offset).max(0.0);
        sanitize_f32(v.powf(self.power), 0.0)
    }

    fn is_neutral(self) -> bool {
        (self.slope - 1.0).abs() <= 1e-6
            && self.offset.abs() <= 1e-6
            && (self.power - 1.0).abs() <= 1e-6
    }
}

/// ASC CDL color decision (slope/offset/power per channel plus saturation) in straight linear light.
///
/// Follows the public ASC CDL definition with Rec.709 luma weights for saturation, except that
/// results are not clamped to `1.0` so HDR highlights survive; only negatives are clamped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CdlGrade {
    /// Red channel transfer.
    pub red: CdlChannel,
    /// Green channel transfer.
    pub green: CdlChannel,
    /// Blue channel transfer.
    pub blue: CdlChannel,
    /// Saturation around Rec.709 luma (`1.0` = unchanged, `0.0` = monochrome).
    pub saturation: f32,
}

impl CdlGrade {
    /// Neutral grade that leaves every pixel untouched.
    pub const NEUTRAL: Self = Self {
        red: CdlChannel::NEUTRAL,
        green: CdlChannel::NEUTRAL,
        blue: CdlChannel::NEUTRAL,
        saturation: 1.0,
    };

    /// Reads the grade from the effect parameters, clamped to their declared ranges.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let channel = |suffix: &str| CdlChannel {
            slope: params.get_double(&format!("slope_{suffix}"), 1.0, 0.0, 4.0) as f32,
            offset: params.get_double(&format!("offset_{suffix}"), 0.0, -1.0, 1.0) as f32,
            power: params.get_double(&format!("power_{suffix}"), 1.0, 0.1, 4.0) as f32,
        };
        Self {
            red: channel("r"),
            green: channel("g"),
            blue: channel("b"),
            saturation: params.get_double("saturation", 1.0, 0.0, 4.0) as f32,
        }
    }

    /// Returns `true` when the grade cannot change any pixel.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.red.is_neutral()
            && self.green.is_neutral()
            && self.blue.is_neutral()
            && (self.saturation - 1.0).abs() <= 1e-6
    }

    /// Grades one straight-alpha linear pixel. Fully transparent pixels stay transparent.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F) -> Rgba32F {
        let p = px.sanitized();
        if p.a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        let r = self.red.apply(p.r);
        let g = self.green.apply(p.g);
        let b = self.blue.apply(p.b);
        let luma = Rgba32F::new(r, g, b, p.a).luma_rec709();
        let sat = |c: f32| sanitize_f32((luma + self.saturation * (c - luma)).max(0.0), 0.0);
        Rgba32F::new(sat(r), sat(g), sat(b), p.a)
    }
}

/// Primary color corrector driven by ASC CDL slope/offset/power and saturation.
#[derive(Debug, Default)]
pub struct CdlGradeEffect;

impl EffectPlugin for CdlGradeEffect {
    fn descriptor(&self) -> EffectDescriptor {
        let mut params = Vec::with_capacity(10);
        for (suffix, name) in [("r", "Red"), ("g", "Green"), ("b", "Blue")] {
            params.push(ParamDescriptor::double(
                format!("slope_{suffix}"),
                format!("Slope {name}"),
                format!("Multiplies the {name} channel"),
                1.0,
                0.0,
                4.0,
            ));
            params.push(ParamDescriptor::double(
                format!("offset_{suffix}"),
                format!("Offset {name}"),
                format!("Adds to the {name} channel after the slope"),
                0.0,
                -1.0,
                1.0,
            ));
            params.push(ParamDescriptor::double(
                format!("power_{suffix}"),
                format!("Power {name}"),
                format!("Exponent for the {name} channel (above 1 darkens midtones)"),
                1.0,
                0.1,
                4.0,
            ));
        }
        params.push(ParamDescriptor::double(
            "saturation",
            "Saturation",
            "Color intensity around Rec.709 luma (0 = monochrome)",
            1.0,
            0.0,
            4.0,
        ));

        EffectDescriptor {
            identifier: CDL_GRADE_ID.to_owned(),
            label: "Bulldog Tone Wheels".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Primary color correction with per-channel slope, offset and power plus saturation, following the open ASC CDL model in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params,
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        CdlGrade::from_params(params)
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
        let grade = CdlGrade::from_params(params);
        let width = src.width();
        output.resize_clear(width, src.height())?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = grade.apply(*s);
                }
            }
        })
    }
}

/// OpenFX identifier for the Dulcia Nitentia Tone Tint effect.
pub const TONE_TINT_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.tone_tint";

const TINT_SHADOWS: [f64; 4] = [0.02, 0.03, 0.10, 1.0];
const TINT_MIDTONES: [f64; 4] = [0.45, 0.38, 0.30, 1.0];
const TINT_HIGHLIGHTS: [f64; 4] = [1.0, 0.94, 0.82, 1.0];

/// Shadow → midtone → highlight color ramp driven by image brightness (duotone / tritone).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneRamp {
    /// Color for the darkest tones.
    pub shadows: Rgba32F,
    /// Color for mid-grey.
    pub midtones: Rgba32F,
    /// Color for the brightest tones.
    pub highlights: Rgba32F,
    /// Blend between the original (`0`) and the fully tinted image (`1`).
    pub mix: f32,
}

impl ToneRamp {
    /// Reads the ramp from the effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let color = |name: &str, default: [f64; 4]| {
            let [r, g, b, _] = params.get_rgba(name, default);
            Rgba32F::new(r, g, b, 1.0)
        };
        Self {
            shadows: color("shadows", TINT_SHADOWS),
            midtones: color("midtones", TINT_MIDTONES),
            highlights: color("highlights", TINT_HIGHLIGHTS),
            mix: params.get_double("mix", 1.0, 0.0, 1.0) as f32,
        }
    }

    /// Tints one straight-alpha linear pixel. Fully transparent pixels stay transparent.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F) -> Rgba32F {
        let p = px.sanitized();
        if p.a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        let luma = p.luma_rec709().max(0.0);
        // Rank brightness perceptually so the midtone color lands on mid-grey, not 50 % linear.
        let t = safe_clamp_f32(
            Rgba32F::new(luma, luma, luma, 1.0)
                .from_linear(ColorSpace::Srgb)
                .r,
            0.0,
            1.0,
        );
        let tint = if t < 0.5 {
            self.shadows.lerp(self.midtones, t * 2.0)
        } else {
            self.midtones.lerp(self.highlights, t * 2.0 - 1.0)
        };
        // Highlights above 1.0 keep their energy (HDR) instead of clipping to the highlight color.
        let graded = tint.scale_rgb(luma.max(1.0));
        p.lerp(Rgba32F::new(graded.r, graded.g, graded.b, p.a), self.mix)
    }
}

/// Re-colors the image along a shadow/midtone/highlight ramp by brightness.
#[derive(Debug, Default)]
pub struct ToneTintEffect;

impl EffectPlugin for ToneTintEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TONE_TINT_ID.to_owned(),
            label: "Bulldog Tone Tint".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Re-colors the image by brightness along a shadow, midtone and highlight color ramp (duotone or tritone looks).".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::rgba(
                    "shadows",
                    "Shadows",
                    "Color given to the darkest tones",
                    TINT_SHADOWS,
                ),
                ParamDescriptor::rgba(
                    "midtones",
                    "Midtones",
                    "Color given to mid-grey (match Shadows or Highlights for a duotone)",
                    TINT_MIDTONES,
                ),
                ParamDescriptor::rgba(
                    "highlights",
                    "Highlights",
                    "Color given to the brightest tones",
                    TINT_HIGHLIGHTS,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between the original and the tinted image",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("mix", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let ramp = ToneRamp::from_params(params);
        let width = src.width();
        output.resize_clear(width, src.height())?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = ramp.apply(*s);
                }
            }
        })
    }
}

/// OpenFX identifier for the Dulcia Nitentia Silver Retain effect.
pub const SILVER_RETAIN_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.silver_retain";

/// Overlays a black-and-white copy of one perceptual channel value onto itself.
#[inline]
fn overlay(base: f32, blend: f32) -> f32 {
    if base < 0.5 {
        2.0 * base * blend
    } else {
        1.0 - 2.0 * (1.0 - base) * (1.0 - blend)
    }
}

/// Silver-retention look: overlay of the image's own luma, giving higher contrast and lower
/// saturation, as when the bleach step of film processing is skipped.
#[inline]
#[must_use]
pub fn silver_retain(px: Rgba32F, amount: f32) -> Rgba32F {
    let p = px.sanitized();
    if p.a <= 1e-6 {
        return Rgba32F::TRANSPARENT;
    }
    let clipped = Rgba32F::new(p.r.min(1.0), p.g.min(1.0), p.b.min(1.0), p.a);
    let enc = clipped.from_linear(ColorSpace::Srgb);
    let luma = safe_clamp_f32(enc.luma_rec709(), 0.0, 1.0);
    let mixed = enc.lerp(
        Rgba32F::new(
            overlay(enc.r, luma),
            overlay(enc.g, luma),
            overlay(enc.b, luma),
            p.a,
        ),
        amount,
    );
    let lin = mixed.to_linear(ColorSpace::Srgb);
    // HDR energy above 1.0 is passed through untouched.
    Rgba32F::new(
        lin.r + (p.r - clipped.r),
        lin.g + (p.g - clipped.g),
        lin.b + (p.b - clipped.b),
        p.a,
    )
}

/// Film-process look that keeps the silver in the image: punchier contrast, muted color.
#[derive(Debug, Default)]
pub struct SilverRetainEffect;

impl EffectPlugin for SilverRetainEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SILVER_RETAIN_ID.to_owned(),
            label: "Bulldog Silver Retain".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Skipped-bleach film look: overlays the image's own black-and-white copy for stronger contrast and muted color.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![ParamDescriptor::double(
                "amount",
                "Amount",
                "Strength of the silver-retention look",
                0.7,
                0.0,
                1.0,
            )],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("amount", 0.7, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let amount = params.get_double("amount", 0.7, 0.0, 1.0) as f32;
        let width = src.width();
        output.resize_clear(width, src.height())?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = silver_retain(*s, amount);
                }
            }
        })
    }
}

/// OpenFX identifier for the Dulcia Nitentia Film Scatter effect.
pub const FILM_SCATTER_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.film_scatter";

const DEFAULT_SCATTER_COLOR: [f64; 4] = [1.0, 0.22, 0.04, 1.0];

/// Physical red-amber emulsion back-scatter around bright linear highlights with RoD/RoI expansion.
#[derive(Debug, Default)]
pub struct FilmScatterEffect;

impl FilmScatterEffect {
    fn scatter_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 0.65, 0.0, 3.0);
        let radius = params.get_double("radius", 0.02, 0.0, 0.15);
        if intensity <= 1e-6 || radius <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for FilmScatterEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_SCATTER_ID.to_owned(),
            label: "Bulldog Film Scatter".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Simulates film emulsion red-amber back-scatter around intense highlights in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Linear luminance threshold above which highlights scatter",
                    0.7,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Emulsion back-scatter emission strength (0 = off)",
                    0.65,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Spread Radius",
                    "Scatter halo radius normalized to the shorter frame dimension",
                    0.02,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::rgba(
                    "scatter_color",
                    "Scatter Color",
                    "Primary outer emulsion bounce tint (crimson-amber by default)",
                    DEFAULT_SCATTER_COLOR,
                ),
                ParamDescriptor::double(
                    "core_warmth",
                    "Inner Warmth",
                    "Tight warm inner fringe around bright edges before the wider outer halo",
                    0.35,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.65, 0.0, 3.0);
        let radius = params.get_double("radius", 0.02, 0.0, 0.15);
        (intensity <= 1e-6 || radius <= 1e-6).then_some(IdentityClip::Source)
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::scatter_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::scatter_padding(render_window, params);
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
        let threshold = params.get_double("threshold", 0.7, 0.0, 4.0) as f32;
        let intensity = params.get_double("intensity", 0.65, 0.0, 3.0) as f32;
        let radius_norm = params.get_double("radius", 0.02, 0.0, 0.15);
        let [sr, sg, sb, _] = params.get_rgba("scatter_color", DEFAULT_SCATTER_COLOR);
        let core_warmth = params.get_double("core_warmth", 0.35, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        let radius_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        if intensity <= 1e-6 || radius_px == 0 {
            return output.copy_from(src);
        }

        let mut highlights = pool.acquire(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        // Extract highlight energy above threshold, weighted by source alpha.
        let extract_res = render_rows_parallel(&mut highlights, ctx.abort, |y, row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, h_px) in s_row.iter().zip(row.iter_mut()) {
                    let clean = s.sanitized();
                    let luma = clean.luma_rec709().max(0.0);
                    let excess = (luma - threshold).max(0.0) * clean.a;
                    // Store alpha = 1.0 so gaussian_approx_blur convolves scalar highlight
                    // energy without unpremultiplying away spatial falloff over transparency.
                    *h_px = Rgba32F::new(excess, excess, excess, 1.0);
                }
            }
        });
        if let Err(err) = extract_res {
            pool.release(highlights);
            return Err(err);
        }

        let mut wide_halo = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;
        let wide_res = gaussian_approx_blur(
            &highlights,
            &mut wide_halo,
            &mut scratch,
            radius_px,
            ctx.abort,
        );
        if let Err(err) = wide_res {
            pool.release(highlights);
            pool.release(wide_halo);
            pool.release(scratch);
            return Err(err);
        }

        let tight_halo = if core_warmth > 1e-6 && radius_px >= 2 {
            let mut tight = pool.acquire(width, height)?;
            let tight_r = (radius_px / 3).max(1);
            let tight_res =
                gaussian_approx_blur(&highlights, &mut tight, &mut scratch, tight_r, ctx.abort);
            if let Err(err) = tight_res {
                pool.release(highlights);
                pool.release(wide_halo);
                pool.release(scratch);
                pool.release(tight);
                return Err(err);
            }
            Some(tight)
        } else {
            None
        };
        pool.release(highlights);
        pool.release(scratch);

        output.resize_clear(width, height)?;
        let wide_pixels = wide_halo.pixels();
        let tight_pixels = tight_halo.as_ref().map(LinearFrame::pixels);

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(w_row)) = (
                src_pixels.get(range.clone()),
                wide_pixels.get(range.clone()),
            ) {
                let t_row = tight_pixels.and_then(|tp| tp.get(range));
                for (i, ((s, w_px), o)) in s_row
                    .iter()
                    .zip(w_row.iter())
                    .zip(out_row.iter_mut())
                    .enumerate()
                {
                    let clean = s.sanitized();
                    let w_energy = w_px.r.max(0.0) * intensity;
                    let t_energy = t_row
                        .and_then(|tr| tr.get(i))
                        .map_or(0.0, |p| p.r.max(0.0) * intensity * core_warmth);

                    let add_r = w_energy * sr + t_energy;
                    let add_g = w_energy * sg + t_energy * 0.55;
                    let add_b = w_energy * sb + t_energy * 0.12;

                    let (pre_r, pre_g, pre_b) = if clean.a <= 1e-6 {
                        (add_r, add_g, add_b)
                    } else {
                        (
                            clean.r.max(0.0) * clean.a + add_r,
                            clean.g.max(0.0) * clean.a + add_g,
                            clean.b.max(0.0) * clean.a + add_b,
                        )
                    };

                    let scatter_alpha = safe_clamp_f32(add_r.max(add_g).max(add_b), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + scatter_alpha * (1.0 - clean.a), 0.0, 1.0);
                    if out_a <= 1e-6 {
                        *o = Rgba32F::TRANSPARENT;
                    } else {
                        let inv_a = 1.0 / out_a;
                        *o = Rgba32F::new(
                            sanitize_f32(pre_r * inv_a, 0.0).max(0.0),
                            sanitize_f32(pre_g * inv_a, 0.0).max(0.0),
                            sanitize_f32(pre_b * inv_a, 0.0).max(0.0),
                            out_a,
                        );
                    }
                }
            }
        });
        pool.release(wide_halo);
        if let Some(tight) = tight_halo {
            pool.release(tight);
        }
        comp_res
    }
}

/// OpenFX identifier for the Dulcia Nitentia Focal Tilt effect.
pub const FOCAL_TILT_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.focal_tilt";

const FOCAL_TILT_MODES: [&str; 2] = ["Linear Band", "Radial Spot"];

/// Resolution-independent planar/radial selective focus blur using a 2-stage linear Gaussian
/// pyramid to avoid mid-transition ghosting, with optional miniature saturation punch.
#[derive(Debug, Default)]
pub struct FocalTiltEffect;

impl EffectPlugin for FocalTiltEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FOCAL_TILT_ID.to_owned(),
            label: "Bulldog Focal Tilt".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Selective linear-light depth-of-field tilt blur with rotatable focus band or radial focal spot.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Focus Shape",
                    "Geometry of the in-focus zone (Linear Band or Radial Spot)",
                    0,
                    &FOCAL_TILT_MODES,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Focus Center",
                    "Normalized anchor point of the sharp focus zone",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Band Angle",
                    "Rotation angle in degrees for Linear Band mode (0 = horizontal)",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "focus_width",
                    "Focus Width",
                    "Half-width of the fully sharp focus zone in frame-height units",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "falloff",
                    "Transition Falloff",
                    "Smooth distance from full sharpness to maximum defocus blur",
                    0.25,
                    0.01,
                    1.0,
                ),
                ParamDescriptor::double(
                    "blur_radius",
                    "Blur Radius",
                    "Maximum out-of-focus blur radius normalized to the shorter frame dimension",
                    0.018,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "saturation_boost",
                    "Saturation Boost",
                    "Optional linear Rec.709 saturation adjustment for miniature-scene punch",
                    0.0,
                    -0.5,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let radial = params.get_choice("mode", 0, FOCAL_TILT_MODES.len()) == 1;
        if radial {
            Some(OverlaySpec::new(
                vec![
                    OverlayHandle::new("center", "Focus Center")
                        .with_shape(HandleShape::Crosshair)
                        .with_color([0.18, 0.90, 1.0, 1.0]),
                    OverlayHandle::radius(
                        "focus_width",
                        "Focus Radius",
                        Some("center"),
                        [0.5, 0.5],
                        0.0,
                        0.5,
                    )
                    .with_color([1.0, 0.78, 0.22, 1.0]),
                ],
                Vec::new(),
                vec![OverlayGuide::Circle {
                    center_handle: Some(0),
                    center_fallback: [0.5, 0.5],
                    radius_param: "focus_width".to_owned(),
                    radius_scale: 0.5,
                    color: [1.0, 0.78, 0.22, 0.85],
                    dashed: false,
                }],
            ))
        } else {
            Some(OverlaySpec::new(
                vec![
                    OverlayHandle::new("center", "Focus Center")
                        .with_shape(HandleShape::Crosshair)
                        .with_color([0.18, 0.90, 1.0, 1.0]),
                    OverlayHandle::angle(
                        "angle_deg",
                        "Band Angle",
                        Some("center"),
                        [0.5, 0.5],
                        0.22,
                        0.0,
                    )
                    .with_color([0.45, 0.92, 1.0, 1.0]),
                    OverlayHandle::radius(
                        "focus_width",
                        "Focus Width",
                        Some("center"),
                        [0.5, 0.5],
                        90.0,
                        0.5,
                    )
                    .with_color([1.0, 0.78, 0.22, 1.0]),
                ],
                Vec::new(),
                vec![OverlayGuide::SpanLine {
                    anchor_handle: Some(0),
                    anchor_fallback: [0.5, 0.5],
                    angle_param: Some("angle_deg".to_owned()),
                    angle_offset_deg: 0.0,
                    half_length: 0.45,
                    color: [0.18, 0.90, 1.0, 0.85],
                    dashed: false,
                }],
            ))
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let blur = params.get_double("blur_radius", 0.018, 0.0, 0.12);
        let sat = params.get_double("saturation_boost", 0.0, -0.5, 1.0);
        (blur <= 1e-6 && sat.abs() <= 1e-6).then_some(IdentityClip::Source)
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
        let radial = params.get_choice("mode", 0, FOCAL_TILT_MODES.len()) == 1;
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let angle = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let focus_w = params.get_double("focus_width", 0.22, 0.0, 1.0) as f32;
        let falloff = params.get_double("falloff", 0.25, 0.01, 1.0) as f32;
        let blur_norm = params.get_double("blur_radius", 0.018, 0.0, 0.12);
        let sat_boost = params.get_double("saturation_boost", 0.0, -0.5, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        let full_r = normalized_radius_to_pixels(blur_norm, width, height, MAX_BLUR_RADIUS_PX);
        if full_r == 0 && sat_boost.abs() <= 1e-6 {
            return output.copy_from(src);
        }

        let (full_blur, mid_blur) = if full_r > 0 {
            let mut full = pool.acquire(width, height)?;
            let mut scratch = pool.acquire(width, height)?;
            let full_res = gaussian_approx_blur(src, &mut full, &mut scratch, full_r, ctx.abort);
            if let Err(err) = full_res {
                pool.release(full);
                pool.release(scratch);
                return Err(err);
            }
            let mid = if full_r >= 2 {
                let mut m = pool.acquire(width, height)?;
                let mid_r = (full_r / 2).max(1);
                let mid_res = gaussian_approx_blur(src, &mut m, &mut scratch, mid_r, ctx.abort);
                if let Err(err) = mid_res {
                    pool.release(full);
                    pool.release(scratch);
                    pool.release(m);
                    return Err(err);
                }
                Some(m)
            } else {
                None
            };
            pool.release(scratch);
            (Some(full), mid)
        } else {
            (None, None)
        };

        output.resize_clear(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let (sin_a, cos_a) = angle.sin_cos();
        let inv_falloff = safe_div_f32(1.0, falloff, 100.0);
        let sat_mult = 1.0 + sat_boost;

        let src_pixels = src.pixels();
        let full_pixels = full_blur.as_ref().map(LinearFrame::pixels);
        let mid_pixels = mid_blur.as_ref().map(LinearFrame::pixels);
        let w_usize = width as usize;

        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dy = v - cy;
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            let Some(s_row) = src_pixels.get(range.clone()) else {
                return;
            };
            let f_row = full_pixels.and_then(|fp| fp.get(range.clone()));
            let m_row = mid_pixels.and_then(|mp| mp.get(range));

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let mut px = if let Some(fr) = f_row {
                    let u = (x as f32 + 0.5) * inv_w;
                    let dx = (u - cx) * aspect;
                    let dist = if radial {
                        (dx * dx + dy * dy).sqrt()
                    } else {
                        (-dx * sin_a + dy * cos_a).abs()
                    };
                    let t = safe_clamp_f32((dist - focus_w) * inv_falloff, 0.0, 1.0);
                    let defocus = t * t * (3.0 - 2.0 * t);

                    if defocus <= 1e-6 {
                        s.sanitized()
                    } else if let Some(fp) = fr.get(x) {
                        if let Some(mp) = m_row.and_then(|mr| mr.get(x)) {
                            if defocus <= 0.5 {
                                s.premultiply()
                                    .lerp(mp.premultiply(), defocus * 2.0)
                                    .unpremultiply()
                            } else {
                                mp.premultiply()
                                    .lerp(fp.premultiply(), (defocus - 0.5) * 2.0)
                                    .unpremultiply()
                            }
                        } else {
                            s.premultiply()
                                .lerp(fp.premultiply(), defocus)
                                .unpremultiply()
                        }
                    } else {
                        s.sanitized()
                    }
                } else {
                    s.sanitized()
                };

                if sat_boost.abs() > 1e-6 && px.a > 1e-6 {
                    let luma = px.luma_rec709();
                    px = Rgba32F::new(
                        sanitize_f32(luma + (px.r - luma) * sat_mult, 0.0).max(0.0),
                        sanitize_f32(luma + (px.g - luma) * sat_mult, 0.0).max(0.0),
                        sanitize_f32(luma + (px.b - luma) * sat_mult, 0.0).max(0.0),
                        px.a,
                    );
                }
                *o = px;
            }
        });

        if let Some(f) = full_blur {
            pool.release(f);
        }
        if let Some(m) = mid_blur {
            pool.release(m);
        }
        comp_res
    }
}

/// OpenFX identifier for the Dulcia Nitentia Hue Isolate secondary color effect.
pub const HUE_ISOLATE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.hue_isolate";

const DEFAULT_TARGET_COLOR: [f64; 4] = [0.85, 0.12, 0.12, 1.0];

#[inline]
fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let v = max_c;
    let s = if max_c > 1e-6 { delta / max_c } else { 0.0 };
    let h = if delta <= 1e-6 {
        0.0
    } else if (max_c - r).abs() <= 1e-7 {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if (max_c - g).abs() <= 1e-7 {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (h.rem_euclid(360.0), safe_clamp_f32(s, 0.0, 1.0), v.max(0.0))
}

#[inline]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let s = safe_clamp_f32(s, 0.0, 1.0);
    let v = v.max(0.0);
    if s <= 1e-6 {
        return (v, v, v);
    }
    let sector = h.rem_euclid(360.0) / 60.0;
    let i = sector.floor() as i32;
    let f = sector - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// Secondary HSV hue selection, color isolation, and hue replacement in HDR-safe linear light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HueIsolator {
    target_hue: f32,
    hue_range: f32,
    softness: f32,
    min_sat: f32,
    hue_shift: f32,
    in_sat: f32,
    out_sat: f32,
    invert: bool,
}

impl HueIsolator {
    /// Reads secondary hue isolation parameters from an OpenFX `ParamSet`.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let [tr, tg, tb, _] = params.get_rgba("target_color", DEFAULT_TARGET_COLOR);
        let enc_target =
            Rgba32F::new(tr.max(0.0), tg.max(0.0), tb.max(0.0), 1.0).from_linear(ColorSpace::Srgb);
        let (target_hue, _, _) = rgb_to_hsv(enc_target.r, enc_target.g, enc_target.b);
        Self {
            target_hue,
            hue_range: params.get_double("hue_range", 30.0, 1.0, 180.0) as f32,
            softness: params.get_double("softness", 20.0, 0.0, 90.0) as f32,
            min_sat: params.get_double("min_saturation", 0.15, 0.0, 1.0) as f32,
            hue_shift: params.get_double("hue_shift", 0.0, -180.0, 180.0) as f32,
            in_sat: params.get_double("in_saturation", 1.0, 0.0, 2.5) as f32,
            out_sat: params.get_double("outside_saturation", 0.0, 0.0, 2.0) as f32,
            invert: params.get_bool("invert", false),
        }
    }

    /// Returns `true` when neither hue nor saturation changes inside or outside the selection.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.hue_shift.abs() <= 1e-6
            && (self.in_sat - 1.0).abs() <= 1e-6
            && (self.out_sat - 1.0).abs() <= 1e-6
    }

    /// Applies secondary hue isolation / replacement to one straight-alpha linear pixel.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F) -> Rgba32F {
        let p = px.sanitized();
        if p.a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        let clipped = Rgba32F::new(
            safe_clamp_f32(p.r, 0.0, 1.0),
            safe_clamp_f32(p.g, 0.0, 1.0),
            safe_clamp_f32(p.b, 0.0, 1.0),
            p.a,
        );
        let enc = clipped.from_linear(ColorSpace::Srgb);
        let (h, s, v) = rgb_to_hsv(enc.r, enc.g, enc.b);

        let raw_dh = (h - self.target_hue).rem_euclid(360.0);
        let dh = raw_dh.min(360.0 - raw_dh);
        let hue_mask = if self.softness <= 1e-5 {
            if dh <= self.hue_range { 1.0 } else { 0.0 }
        } else {
            let t = safe_clamp_f32((dh - self.hue_range) / self.softness, 0.0, 1.0);
            1.0 - t * t * (3.0 - 2.0 * t)
        };
        let sat_gate = if self.min_sat <= 1e-5 {
            1.0
        } else {
            let lo = 0.5 * self.min_sat;
            let t = safe_clamp_f32((s - lo) / (self.min_sat - lo).max(1e-5), 0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let mut mask = hue_mask * sat_gate;
        if self.invert {
            mask = 1.0 - mask;
        }

        let h_new = (h + self.hue_shift * mask).rem_euclid(360.0);
        let sat_mult = self.out_sat + (self.in_sat - self.out_sat) * mask;
        let s_new = safe_clamp_f32(s * sat_mult, 0.0, 1.0);
        let (nr, ng, nb) = hsv_to_rgb(h_new, s_new, v);
        let lin = Rgba32F::new(nr, ng, nb, p.a).to_linear(ColorSpace::Srgb);
        // Preserve HDR headroom above 1.0 cleanly.
        Rgba32F::new(
            sanitize_f32(lin.r + (p.r - clipped.r).max(0.0), 0.0).max(0.0),
            sanitize_f32(lin.g + (p.g - clipped.g).max(0.0), 0.0).max(0.0),
            sanitize_f32(lin.b + (p.b - clipped.b).max(0.0), 0.0).max(0.0),
            p.a,
        )
    }
}

/// Secondary color isolation and hue-band replacement filter.
#[derive(Debug, Default)]
pub struct HueIsolateEffect;

impl EffectPlugin for HueIsolateEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: HUE_ISOLATE_ID.to_owned(),
            label: "Bulldog Hue Isolate".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Isolates, desaturates, or shifts a selected hue band with smooth angular falloff and HDR preservation.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::rgba(
                    "target_color",
                    "Target Color",
                    "Reference color defining the center hue of the secondary selection",
                    DEFAULT_TARGET_COLOR,
                ),
                ParamDescriptor::double(
                    "hue_range",
                    "Hue Width",
                    "Half-width of the selected hue band in degrees",
                    30.0,
                    1.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Edge Softness",
                    "Smooth feathering angle outside the selected hue band in degrees",
                    20.0,
                    0.0,
                    90.0,
                ),
                ParamDescriptor::double(
                    "min_saturation",
                    "Min Saturation",
                    "Minimum saturation required before pixels join the hue selection",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "hue_shift",
                    "Hue Shift",
                    "Hue rotation in degrees applied to the selected band",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "in_saturation",
                    "Inside Saturation",
                    "Saturation multiplier applied inside the selected hue band",
                    1.0,
                    0.0,
                    2.5,
                ),
                ParamDescriptor::double(
                    "outside_saturation",
                    "Outside Saturation",
                    "Saturation multiplier outside the selected hue band (0 = monochrome isolation)",
                    0.0,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert Selection",
                    "Swap inside and outside hue masks",
                    false,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        HueIsolator::from_params(params)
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
        let iso = HueIsolator::from_params(params);
        if iso.is_neutral() {
            return output.copy_from(src);
        }
        let width = src.width();
        output.resize_clear(width, src.height())?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = iso.apply(*s);
                }
            }
        })
    }
}

/// OpenFX identifier for the Dulcia Nitentia Bilateral Smooth effect.
pub const BILATERAL_SMOOTH_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.bilateral_smooth";

const MAX_BILATERAL_TAPS: usize = 8;

#[inline]
fn perceptual_ycbcr(px: Rgba32F) -> (f32, f32, f32) {
    let r = px.r.max(0.0);
    let g = px.g.max(0.0);
    let b = px.b.max(0.0);
    let enc = Rgba32F::new(r.min(1.0), g.min(1.0), b.min(1.0), px.a).from_linear(ColorSpace::Srgb);
    let er = enc.r + 0.25 * (r - 1.0).max(0.0).ln_1p();
    let eg = enc.g + 0.25 * (g - 1.0).max(0.0).ln_1p();
    let eb = enc.b + 0.25 * (b - 1.0).max(0.0).ln_1p();
    let y = 0.2126 * er + 0.7152 * eg + 0.0722 * eb;
    (y, eb - y, er - y)
}

#[inline]
fn bilateral_range_weight(
    center: (f32, f32, f32),
    sample: (f32, f32, f32),
    inv_chroma: f32,
    inv_two_sigma_r2: f32,
) -> f32 {
    let dy = sample.0 - center.0;
    let dcb = (sample.1 - center.1) * inv_chroma;
    let dcr = (sample.2 - center.2) * inv_chroma;
    let dist_sq = dy * dy + 0.5 * (dcb * dcb + dcr * dcr);
    (-dist_sq * inv_two_sigma_r2).exp()
}

#[inline]
fn skin_tone_mask(px: Rgba32F) -> f32 {
    let enc = Rgba32F::new(
        safe_clamp_f32(px.r, 0.0, 1.0),
        safe_clamp_f32(px.g, 0.0, 1.0),
        safe_clamp_f32(px.b, 0.0, 1.0),
        px.a,
    )
    .from_linear(ColorSpace::Srgb);
    let (h, s, v) = rgb_to_hsv(enc.r, enc.g, enc.b);
    let raw_dh = (h - 22.0).rem_euclid(360.0);
    let dh = raw_dh.min(360.0 - raw_dh);
    let ht = safe_clamp_f32((dh - 24.0) / 16.0, 0.0, 1.0);
    let hue_w = 1.0 - ht * ht * (3.0 - 2.0 * ht);
    let st_lo = safe_clamp_f32((s - 0.06) / 0.10, 0.0, 1.0);
    let sat_lo = st_lo * st_lo * (3.0 - 2.0 * st_lo);
    let st_hi = safe_clamp_f32((s - 0.72) / 0.20, 0.0, 1.0);
    let sat_hi = 1.0 - st_hi * st_hi * (3.0 - 2.0 * st_hi);
    let vt = safe_clamp_f32((v - 0.08) / 0.10, 0.0, 1.0);
    let val_w = vt * vt * (3.0 - 2.0 * vt);
    hue_w * sat_lo * sat_hi * val_w
}

fn bilateral_tap_table(radius_px: u32) -> (usize, [(i32, f32); MAX_BILATERAL_TAPS]) {
    let half_taps = (radius_px as usize).clamp(1, MAX_BILATERAL_TAPS);
    let radius_f = radius_px as f32;
    let sigma_s = (radius_f * 0.65).max(0.85);
    let inv_two_sigma_s2 = safe_div_f32(0.5, sigma_s * sigma_s, 0.5);
    let extra = (radius_f - half_taps as f32).max(0.0);
    let denom = half_taps.saturating_sub(1).max(1) as f32;

    let mut taps = [(0_i32, 0.0_f32); MAX_BILATERAL_TAPS];
    let mut prev_off = 0_i32;
    for (idx, slot) in taps.iter_mut().take(half_taps).enumerate() {
        let k = (idx + 1) as f32;
        let frac = (idx as f32) / denom;
        let raw_off = (k + extra * frac * frac).round() as i32;
        let off = raw_off.max(prev_off + 1);
        let span = (off - prev_off) as f32;
        let d = off as f32;
        *slot = (off, (-d * d * inv_two_sigma_s2).exp() * span);
        prev_off = off;
    }
    (half_taps, taps)
}

/// Edge-preserving separable bilateral spatial denoiser and optional warm skin-tone smoother.
#[derive(Debug, Default)]
pub struct BilateralSmoothEffect;

impl EffectPlugin for BilateralSmoothEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: BILATERAL_SMOOTH_ID.to_owned(),
            label: "Bulldog Bilateral Smooth".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Edge-preserving separable bilateral spatial denoiser with separate chrominance smoothing and optional warm skin-tone targeting.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "radius",
                    "Radius",
                    "Spatial smoothing radius normalized to the shorter frame dimension",
                    0.006,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::double(
                    "edge_threshold",
                    "Edge Preserve",
                    "Perceptual tonal threshold controlling where edges remain sharp",
                    0.14,
                    0.01,
                    1.0,
                ),
                ParamDescriptor::double(
                    "chroma_weight",
                    "Chroma Smooth",
                    "Additional smoothing tolerance for chrominance relative to luminance",
                    1.5,
                    1.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "skin_focus",
                    "Skin Focus",
                    "Restricts smoothing progressively to warm skin-tone hues (0 = full frame)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original image (0.0) and smoothed image (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let radius = params.get_double("radius", 0.006, 0.0, 0.04);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        (radius <= 1e-6 || mix <= 1e-6).then_some(IdentityClip::Source)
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
        let radius_norm = params.get_double("radius", 0.006, 0.0, 0.04);
        let sigma_r = params.get_double("edge_threshold", 0.14, 0.01, 1.0) as f32;
        let chroma_weight = params.get_double("chroma_weight", 1.5, 1.0, 4.0) as f32;
        let skin_focus = params.get_double("skin_focus", 0.0, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        if radius_norm <= 1e-6 || mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        let radius_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        if radius_px == 0 {
            return output.copy_from(src);
        }

        let (half_taps, taps) = bilateral_tap_table(radius_px);
        let inv_two_sigma_r2 = safe_div_f32(0.5, sigma_r * sigma_r, 50.0);
        let inv_chroma = safe_div_f32(1.0, chroma_weight, 1.0);

        let mut temp = pool.acquire(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;
        let max_x = width.saturating_sub(1) as i32;
        let max_y = height.saturating_sub(1) as i32;

        // Pass 1: Horizontal edge-preserving bilateral pass.
        let horiz_res = render_rows_parallel(&mut temp, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let c = s.sanitized();
                if c.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let cycb = perceptual_ycbcr(c);
                let mut acc_r = c.r * c.a;
                let mut acc_g = c.g * c.a;
                let mut acc_b = c.b * c.a;
                let mut w_sum = c.a;
                let xi = x as i32;

                for &(off, w_s) in taps.iter().take(half_taps) {
                    for sx in [xi.saturating_sub(off), xi.saturating_add(off)] {
                        let cx = sx.clamp(0, max_x) as usize;
                        if let Some(n_raw) = s_row.get(cx) {
                            let n = n_raw.sanitized();
                            if n.a > 1e-6 {
                                let w_r = bilateral_range_weight(
                                    cycb,
                                    perceptual_ycbcr(n),
                                    inv_chroma,
                                    inv_two_sigma_r2,
                                );
                                let w = w_s * w_r * n.a;
                                acc_r += n.r * w;
                                acc_g += n.g * w;
                                acc_b += n.b * w;
                                w_sum += w;
                            }
                        }
                    }
                }
                let inv_w = safe_div_f32(1.0, w_sum, 0.0);
                *o = Rgba32F::new(
                    sanitize_f32(acc_r * inv_w, c.r).max(0.0),
                    sanitize_f32(acc_g * inv_w, c.g).max(0.0),
                    sanitize_f32(acc_b * inv_w, c.b).max(0.0),
                    c.a,
                );
            }
        });
        if let Err(err) = horiz_res {
            pool.release(temp);
            return Err(err);
        }

        if let Err(err) = output.resize_clear(width, height) {
            pool.release(temp);
            return Err(err);
        }

        let temp_pixels = temp.pixels();
        // Pass 2: Vertical edge-preserving bilateral pass + optional skin-tone focus and mix.
        let vert_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            let Some(t_row) = temp_pixels.get(start..start + w_usize) else {
                return;
            };
            let yi = y as i32;

            for (x, ((s, t), o)) in s_row
                .iter()
                .zip(t_row.iter())
                .zip(out_row.iter_mut())
                .enumerate()
            {
                let orig = s.sanitized();
                if orig.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let c = t.sanitized();
                let cycb = perceptual_ycbcr(c);
                let mut acc_r = c.r * c.a;
                let mut acc_g = c.g * c.a;
                let mut acc_b = c.b * c.a;
                let mut w_sum = c.a;

                for &(off, w_s) in taps.iter().take(half_taps) {
                    for sy in [yi.saturating_sub(off), yi.saturating_add(off)] {
                        let cy = sy.clamp(0, max_y) as usize;
                        let idx = cy.saturating_mul(w_usize).saturating_add(x);
                        if let Some(n_raw) = temp_pixels.get(idx) {
                            let n = n_raw.sanitized();
                            if n.a > 1e-6 {
                                let w_r = bilateral_range_weight(
                                    cycb,
                                    perceptual_ycbcr(n),
                                    inv_chroma,
                                    inv_two_sigma_r2,
                                );
                                let w = w_s * w_r * n.a;
                                acc_r += n.r * w;
                                acc_g += n.g * w;
                                acc_b += n.b * w;
                                w_sum += w;
                            }
                        }
                    }
                }
                let inv_w = safe_div_f32(1.0, w_sum, 0.0);
                let smoothed = Rgba32F::new(
                    sanitize_f32(acc_r * inv_w, orig.r).max(0.0),
                    sanitize_f32(acc_g * inv_w, orig.g).max(0.0),
                    sanitize_f32(acc_b * inv_w, orig.b).max(0.0),
                    orig.a,
                );
                let eff_mix = if skin_focus <= 1e-6 {
                    mix
                } else {
                    let mask = skin_tone_mask(orig);
                    mix * (1.0 - skin_focus + skin_focus * mask)
                };
                *o = orig.lerp(smoothed, eff_mix);
            }
        });
        pool.release(temp);
        vert_res
    }
}

/// Returns static descriptors for every plugin in the Dulcia Nitentia suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// OpenFX identifier for the Dulcia Nitentia Filmic Curve tone mapper.
pub const FILMIC_CURVE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.filmic_curve";

const FILMIC_PIVOT: f32 = 0.18;

#[inline]
fn eval_filmic_channel(x: f32, contrast: f32, toe: f32, shoulder: f32, white_point: f32) -> f32 {
    let mut v = sanitize_f32(x, 0.0).max(0.0);
    if v <= 1e-7 {
        return 0.0;
    }

    // Midtone contrast pivoted around 18% photographic middle grey.
    if (contrast - 1.0).abs() > 1e-5 {
        v = FILMIC_PIVOT * (v / FILMIC_PIVOT).powf(contrast);
    }

    // Smooth filmic toe deepening shadows while preserving continuity at 0 and middle grey.
    if toe > 1e-5 {
        let toe_k = 0.045 * toe;
        let p = toe * 0.55;
        let scale_anchor = (FILMIC_PIVOT / (FILMIC_PIVOT + toe_k)).powf(p);
        let shaped = v * (v / (v + toe_k)).powf(p);
        v = safe_div_f32(shaped, scale_anchor, shaped);
    }

    // Smooth rational HDR shoulder compressing highlights cleanly toward display white.
    if shoulder > 1e-5 {
        let w = white_point.max(1.0);
        let inv_w2 = 1.0 / (w * w);
        let raw_sh = (v * (1.0 + v * inv_w2)) / (1.0 + v);
        let white_val = (w * (1.0 + w * inv_w2)) / (1.0 + w);
        let norm_sh = safe_div_f32(raw_sh, white_val, raw_sh);
        v = v + (norm_sh - v) * shoulder;
    }

    sanitize_f32(v, 0.0).max(0.0)
}

/// Parametric filmic S-curve tone mapper with independent shadow/highlight recovery,
/// toe/shoulder HDR-to-SDR roll-off, and optical highlight desaturation in linear light.
#[derive(Debug, Default)]
pub struct FilmicCurveEffect;

impl EffectPlugin for FilmicCurveEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILMIC_CURVE_ID.to_owned(),
            label: "Bulldog Filmic Curve".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Parametric filmic tone curve with independent shadow and highlight recovery, toe/shoulder HDR compression, and natural highlight desaturation.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "exposure",
                    "Exposure (Stops)",
                    "Linear exposure adjustment in photographic stops",
                    0.0,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Midtone Contrast",
                    "Contrast slope pivoted around 18% middle grey",
                    1.0,
                    0.4,
                    2.2,
                ),
                ParamDescriptor::double(
                    "shadows",
                    "Shadow Recovery",
                    "Independent low-luminance lift (+) or crush (-)",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "highlights",
                    "Highlight Recovery",
                    "Independent high-luminance pull-down (-) or boost (+)",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "toe_strength",
                    "Filmic Toe",
                    "Emulsion shadow toe compression strength",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "shoulder_strength",
                    "Filmic Shoulder",
                    "Soft HDR highlight roll-off compression into SDR range",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "white_point",
                    "White Point",
                    "Scene-linear white ceiling mapped smoothly to display white",
                    4.0,
                    1.0,
                    16.0,
                ),
                ParamDescriptor::double(
                    "highlight_desat",
                    "Highlight Roll-Off Desat",
                    "Optical highlight desaturation toward neutral white near peak luminance",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and filmic tone curve (1.0)",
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
            return Some(IdentityClip::Source);
        }
        let exposure = params.get_double("exposure", 0.0, -4.0, 4.0);
        let contrast = params.get_double("contrast", 1.0, 0.4, 2.2);
        let shadows = params.get_double("shadows", 0.0, -1.0, 1.0);
        let highlights = params.get_double("highlights", 0.0, -1.0, 1.0);
        let toe = params.get_double("toe_strength", 0.25, 0.0, 1.0);
        let shoulder = params.get_double("shoulder_strength", 0.55, 0.0, 1.0);
        let desat = params.get_double("highlight_desat", 0.35, 0.0, 1.0);
        if exposure.abs() <= 1e-6
            && (contrast - 1.0).abs() <= 1e-6
            && shadows.abs() <= 1e-6
            && highlights.abs() <= 1e-6
            && toe <= 1e-6
            && shoulder <= 1e-6
            && desat <= 1e-6
        {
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

        let exposure = params.get_double("exposure", 0.0, -4.0, 4.0) as f32;
        let contrast = params.get_double("contrast", 1.0, 0.4, 2.2) as f32;
        let shadows = params.get_double("shadows", 0.0, -1.0, 1.0) as f32;
        let highlights = params.get_double("highlights", 0.0, -1.0, 1.0) as f32;
        let toe = params.get_double("toe_strength", 0.25, 0.0, 1.0) as f32;
        let shoulder = params.get_double("shoulder_strength", 0.55, 0.0, 1.0) as f32;
        let white_point = params.get_double("white_point", 4.0, 1.0, 16.0) as f32;
        let highlight_desat = params.get_double("highlight_desat", 0.35, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let exp_gain = 2.0_f32.powf(exposure);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }

                let mut r = clean.r.max(0.0) * exp_gain;
                let mut g = clean.g.max(0.0) * exp_gain;
                let mut b = clean.b.max(0.0) * exp_gain;

                if shadows.abs() > 1e-5 || highlights.abs() > 1e-5 {
                    let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                    let sh_mask = (1.0 - safe_div_f32(luma, luma + FILMIC_PIVOT, 0.0)).powi(2);
                    let hi_mask = safe_div_f32(luma, luma + 0.55, 0.0).powi(2);
                    let zone_gain =
                        2.0_f32.powf(shadows * 1.4 * sh_mask + highlights * 1.2 * hi_mask);
                    r *= zone_gain;
                    g *= zone_gain;
                    b *= zone_gain;
                }

                let mut fr = eval_filmic_channel(r, contrast, toe, shoulder, white_point);
                let mut fg = eval_filmic_channel(g, contrast, toe, shoulder, white_point);
                let mut fb = eval_filmic_channel(b, contrast, toe, shoulder, white_point);

                if highlight_desat > 1e-5 {
                    let y_out = (0.2126 * fr + 0.7152 * fg + 0.0722 * fb).max(0.0);
                    let desat_t = safe_clamp_f32((y_out - 0.55) / 0.55, 0.0, 1.0);
                    let dw = desat_t * desat_t * highlight_desat;
                    fr += (y_out - fr) * dw;
                    fg += (y_out - fg) * dw;
                    fb += (y_out - fb) * dw;
                }

                let mapped = Rgba32F::new(fr, fg, fb, clean.a);
                *o = if mix >= 1.0 - 1e-6 {
                    mapped
                } else {
                    clean.lerp(mapped, mix)
                };
            }
        })
    }
}

/// Instantiates every plugin in the Dulcia Nitentia suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(OpticalVignetteEffect),
        Box::new(CdlGradeEffect),
        Box::new(ToneTintEffect),
        Box::new(SilverRetainEffect),
        Box::new(FilmScatterEffect),
        Box::new(FocalTiltEffect),
        Box::new(HueIsolateEffect),
        Box::new(BilateralSmoothEffect),
        Box::new(FilmicCurveEffect),
        Box::new(CubeLutEffect::default()),
        Box::new(TemporalDenoiseEffect),
        Box::new(FilmGrainEffect),
        Box::new(WarmCoolBalanceEffect),
        Box::new(BroadcastSafeEffect),
        Box::new(FilmGateEffect),
        Box::new(VintageStockEffect),
        Box::new(ChannelMixerEffect),
        Box::new(AerialDehazeEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        DULCIA_OPTICAL_VIGNETTE,
        c"br.com.bulldog.complements.dulcia_nitentia.optical_vignette",
        1,
        0,
        || Box::new(OpticalVignetteEffect)
    ),
    (
        DULCIA_CDL_GRADE,
        c"br.com.bulldog.complements.dulcia_nitentia.cdl_grade",
        1,
        0,
        || Box::new(CdlGradeEffect)
    ),
    (
        DULCIA_TONE_TINT,
        c"br.com.bulldog.complements.dulcia_nitentia.tone_tint",
        1,
        0,
        || Box::new(ToneTintEffect)
    ),
    (
        DULCIA_SILVER_RETAIN,
        c"br.com.bulldog.complements.dulcia_nitentia.silver_retain",
        1,
        0,
        || Box::new(SilverRetainEffect)
    ),
    (
        DULCIA_FILM_SCATTER,
        c"br.com.bulldog.complements.dulcia_nitentia.film_scatter",
        1,
        0,
        || Box::new(FilmScatterEffect)
    ),
    (
        DULCIA_FOCAL_TILT,
        c"br.com.bulldog.complements.dulcia_nitentia.focal_tilt",
        1,
        0,
        || Box::new(FocalTiltEffect)
    ),
    (
        DULCIA_HUE_ISOLATE,
        c"br.com.bulldog.complements.dulcia_nitentia.hue_isolate",
        1,
        0,
        || Box::new(HueIsolateEffect)
    ),
    (
        DULCIA_BILATERAL_SMOOTH,
        c"br.com.bulldog.complements.dulcia_nitentia.bilateral_smooth",
        1,
        0,
        || Box::new(BilateralSmoothEffect)
    ),
    (
        DULCIA_FILMIC_CURVE,
        c"br.com.bulldog.complements.dulcia_nitentia.filmic_curve",
        1,
        0,
        || Box::new(FilmicCurveEffect)
    ),
    (
        DULCIA_CUBE_LUT,
        c"br.com.bulldog.complements.dulcia_nitentia.cube_lut",
        1,
        0,
        || Box::new(CubeLutEffect::default())
    ),
    (
        DULCIA_TEMPORAL_DENOISE,
        c"br.com.bulldog.complements.dulcia_nitentia.temporal_denoise",
        1,
        0,
        || Box::new(TemporalDenoiseEffect)
    ),
    (
        DULCIA_FILM_GRAIN,
        c"br.com.bulldog.complements.dulcia_nitentia.film_grain",
        1,
        0,
        || Box::new(FilmGrainEffect)
    ),
    (
        DULCIA_WARM_COOL_BALANCE,
        c"br.com.bulldog.complements.dulcia_nitentia.warm_cool_balance",
        1,
        0,
        || Box::new(WarmCoolBalanceEffect)
    ),
    (
        DULCIA_BROADCAST_SAFE,
        c"br.com.bulldog.complements.dulcia_nitentia.broadcast_safe",
        1,
        0,
        || Box::new(BroadcastSafeEffect)
    ),
    (
        DULCIA_FILM_GATE,
        c"br.com.bulldog.complements.dulcia_nitentia.film_gate",
        1,
        0,
        || Box::new(FilmGateEffect)
    ),
    (
        DULCIA_VINTAGE_STOCK,
        c"br.com.bulldog.complements.dulcia_nitentia.vintage_stock",
        1,
        0,
        || Box::new(VintageStockEffect)
    ),
    (
        DULCIA_CHANNEL_MIXER,
        c"br.com.bulldog.complements.dulcia_nitentia.channel_mixer",
        1,
        0,
        || Box::new(ChannelMixerEffect)
    ),
    (
        DULCIA_AERIAL_DEHAZE,
        c"br.com.bulldog.complements.dulcia_nitentia.aerial_dehaze",
        1,
        0,
        || Box::new(AerialDehazeEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn vignette_determinism_and_corner_falloff() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = OpticalVignetteEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::new(0.5, 0.5, 0.5, 1.0);
        }
        let params = ParamSet::defaults_from(&effect.descriptor().params);
        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };

        let mut f42_a = pool.acquire(32, 32).unwrap();
        let mut f10 = pool.acquire(32, 32).unwrap();
        let mut f42_b = pool.acquire(32, 32).unwrap();

        effect
            .render(&inputs, &mut f42_a, &params, &mk_ctx(42.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10, &params, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f42_b, &params, &mk_ctx(42.0), &mut pool)
            .unwrap();

        // Random timeline scrubbing produces bit-identical results
        assert_eq!(f42_a, f42_b);
        assert_ne!(f42_a, f10);
        // Corner is darker than center
        assert!(f42_a.get_pixel(0, 0).unwrap().r < f42_a.get_pixel(16, 16).unwrap().r);
    }

    fn grade_with(overrides: &[(&str, f64)]) -> CdlGrade {
        let mut params = ParamSet::defaults_from(&CdlGradeEffect.descriptor().params);
        for (name, value) in overrides {
            params.insert(*name, ParamValue::Double(*value));
        }
        CdlGrade::from_params(&params)
    }

    fn render_cdl(src: &LinearFrame, params: &ParamSet) -> LinearFrame {
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, src.width() as i32, src.height() as i32),
            rod: RectD::new(0.0, 0.0, f64::from(src.width()), f64::from(src.height())),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        CdlGradeEffect
            .render(&inputs, &mut out, params, &ctx, &mut pool)
            .unwrap();
        out
    }

    #[test]
    fn cdl_defaults_are_neutral_and_identity() {
        let params = ParamSet::defaults_from(&CdlGradeEffect.descriptor().params);
        assert_eq!(CdlGrade::from_params(&params), CdlGrade::NEUTRAL);
        assert_eq!(
            CdlGradeEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );
        // HDR and mid-grey pass through bit-exact
        for v in [0.0_f32, 0.18, 1.0, 2.5, 40.0] {
            let px = Rgba32F::new(v, v * 0.5, v * 0.25, 0.75);
            assert_eq!(CdlGrade::NEUTRAL.apply(px), px);
        }

        let mut changed = params.clone();
        changed.insert("power_b", ParamValue::Double(1.2));
        assert_eq!(CdlGradeEffect.is_identity(&changed, 0.0), None);
    }

    #[test]
    fn cdl_matches_slope_offset_power_formula() {
        let grade = grade_with(&[("slope_r", 2.0), ("offset_r", 0.1), ("power_r", 2.0)]);
        let out = grade.apply(Rgba32F::new(0.2, 0.2, 0.2, 1.0));
        // (0.2 * 2 + 0.1)^2 = 0.25; other channels untouched
        assert!((out.r - 0.25).abs() < 1e-6);
        assert!((out.g - 0.2).abs() < 1e-6);
        assert!((out.b - 0.2).abs() < 1e-6);
        assert!((out.a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cdl_clamps_negatives_but_keeps_hdr() {
        let grade = grade_with(&[("offset_g", -0.5), ("power_g", 0.5), ("slope_b", 2.0)]);
        let out = grade.apply(Rgba32F::new(4.0, 0.2, 3.0, 1.0));
        assert!((out.r - 4.0).abs() < 1e-6);
        assert_eq!(out.g, 0.0);
        assert!((out.b - 6.0).abs() < 1e-6);
    }

    #[test]
    fn cdl_zero_saturation_yields_rec709_luma() {
        let grade = grade_with(&[("saturation", 0.0)]);
        let px = Rgba32F::new(0.8, 0.3, 0.1, 1.0);
        let out = grade.apply(px);
        let luma = px.luma_rec709();
        for c in [out.r, out.g, out.b] {
            assert!((c - luma).abs() < 1e-6);
        }
    }

    #[test]
    fn cdl_hostile_pixels_stay_finite_and_transparent_stays_clean() {
        let grade = grade_with(&[("offset_r", 0.3), ("power_g", 0.1), ("saturation", 4.0)]);
        for px in [
            Rgba32F::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0),
            Rgba32F::new(-5.0, 0.0, 1e30, 1.0),
            Rgba32F::new(f32::MAX, 0.0, f32::MAX, 1.0),
        ] {
            let out = grade.apply(px);
            for c in [out.r, out.g, out.b, out.a] {
                assert!(c.is_finite() && c >= 0.0, "{out:?}");
            }
        }
        // Offset must not leak color into fully transparent pixels
        assert_eq!(
            grade.apply(Rgba32F::new(0.0, 0.0, 0.0, 0.0)),
            Rgba32F::TRANSPARENT
        );
    }

    #[test]
    fn cdl_render_handles_tiny_frames_and_is_deterministic() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let mut params = ParamSet::defaults_from(&CdlGradeEffect.descriptor().params);
        params.insert("slope_r", ParamValue::Double(1.5));
        params.insert("offset_b", ParamValue::Double(0.05));

        let mut pool = BufferPool::new();
        // 0x0 never reaches render: the core rejects it at allocation time
        assert!(pool.acquire(0, 0).is_err());
        for (w, h) in [(1, 1), (7, 3)] {
            let mut src = pool.acquire(w, h).unwrap();
            for (i, px) in src.pixels_mut().iter_mut().enumerate() {
                let v = i as f32 * 0.1;
                *px = Rgba32F::new(v, 0.5, 0.25, 1.0);
            }
            let a = render_cdl(&src, &params);
            let b = render_cdl(&src, &params);
            assert_eq!(a, b);
            assert_eq!((a.width(), a.height()), (w, h));
            if let (Some(s), Some(o)) = (src.get_pixel(0, 0), a.get_pixel(0, 0)) {
                assert_eq!(o, CdlGrade::from_params(&params).apply(s));
            }
        }
    }

    fn ramp_with(overrides: &[(&str, ParamValue)]) -> ToneRamp {
        let mut params = ParamSet::defaults_from(&ToneTintEffect.descriptor().params);
        for (name, value) in overrides {
            params.insert(*name, value.clone());
        }
        ToneRamp::from_params(&params)
    }

    fn close(a: Rgba32F, b: Rgba32F) -> bool {
        [a.r - b.r, a.g - b.g, a.b - b.b, a.a - b.a]
            .iter()
            .all(|d| d.abs() < 1e-4)
    }

    #[test]
    fn tone_tint_maps_black_grey_white_to_the_ramp() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let ramp = ramp_with(&[]);
        let grey = |v: f32| Rgba32F::new(v, v, v, 1.0);
        assert!(close(ramp.apply(grey(0.0)), ramp.shadows));
        assert!(close(ramp.apply(grey(1.0)), ramp.highlights));
        // Linear 0.2140 is sRGB 0.5: perceptual mid-grey gets the midtone color.
        assert!(close(ramp.apply(grey(0.214_041)), ramp.midtones));
        // HDR above 1.0 scales the highlight color instead of clipping.
        let hdr = ramp.apply(grey(4.0));
        assert!((hdr.r - ramp.highlights.r * 4.0).abs() < 1e-3);
    }

    #[test]
    fn tone_tint_mix_identity_and_hostile_pixels() {
        let mut params = ParamSet::defaults_from(&ToneTintEffect.descriptor().params);
        assert_eq!(ToneTintEffect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(
            ToneTintEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let px = Rgba32F::new(0.6, 0.2, 0.1, 0.5);
        let half = ramp_with(&[("mix", ParamValue::Double(0.5))]);
        let full = ramp_with(&[]);
        assert!(close(half.apply(px), px.lerp(full.apply(px), 0.5)));
        assert!((full.apply(px).a - 0.5).abs() < 1e-6);

        assert_eq!(
            full.apply(Rgba32F::new(0.9, 0.9, 0.9, 0.0)),
            Rgba32F::TRANSPARENT
        );
        let nan = full.apply(Rgba32F::new(f32::NAN, f32::INFINITY, -3.0, 1.0));
        for c in [nan.r, nan.g, nan.b, nan.a] {
            assert!(c.is_finite(), "{nan:?}");
        }
    }

    fn saturation(p: Rgba32F) -> f32 {
        let hi = p.r.max(p.g).max(p.b);
        let lo = p.r.min(p.g).min(p.b);
        (hi - lo) / hi.max(1e-6)
    }

    #[test]
    fn silver_retain_raises_contrast_and_mutes_color() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let dark = Rgba32F::new(0.05, 0.05, 0.05, 1.0);
        let bright = Rgba32F::new(0.7, 0.7, 0.7, 1.0);
        let (od, ob) = (silver_retain(dark, 1.0), silver_retain(bright, 1.0));
        assert!(od.r < dark.r && ob.r > bright.r, "{od:?} {ob:?}");
        // Neutral greys stay neutral.
        assert!((ob.r - ob.g).abs() < 1e-6 && (ob.g - ob.b).abs() < 1e-6);

        let warm = Rgba32F::new(0.6, 0.3, 0.1, 1.0);
        assert!(saturation(silver_retain(warm, 1.0)) < saturation(warm));
        // HDR excess survives.
        let hdr = silver_retain(Rgba32F::new(3.0, 0.5, 0.5, 1.0), 1.0);
        assert!(hdr.r > 2.9);
    }

    #[test]
    fn silver_retain_identity_and_hostile_pixels() {
        let mut params = ParamSet::defaults_from(&SilverRetainEffect.descriptor().params);
        assert_eq!(SilverRetainEffect.is_identity(&params, 0.0), None);
        params.insert("amount", ParamValue::Double(0.0));
        assert_eq!(
            SilverRetainEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let px = Rgba32F::new(0.4, 0.2, 0.6, 0.25);
        let zero = silver_retain(px, 0.0);
        for (a, b) in [
            (zero.r, px.r),
            (zero.g, px.g),
            (zero.b, px.b),
            (zero.a, px.a),
        ] {
            assert!((a - b).abs() < 1e-4, "{zero:?}");
        }
        assert_eq!(
            silver_retain(Rgba32F::new(1.0, 1.0, 1.0, 0.0), 1.0),
            Rgba32F::TRANSPARENT
        );
        let nan = silver_retain(Rgba32F::new(f32::NAN, f32::INFINITY, -2.0, 1.0), 1.0);
        for c in [nan.r, nan.g, nan.b, nan.a] {
            assert!(c.is_finite(), "{nan:?}");
        }
    }

    #[test]
    fn film_scatter_emits_red_amber_halo_expands_rod_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FilmScatterEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 100.0, 100.0), &params, 0.0);
        assert!(rod.x1 < 0.0 && rod.x2 > 100.0);

        params.insert("threshold", ParamValue::Double(0.3));
        params.insert("intensity", ParamValue::Double(1.8));
        params.insert("radius", ParamValue::Double(0.15));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);
        src.set_pixel(12, 12, Rgba32F::new(2.0, 2.0, 2.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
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
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Dark neighbor next to bright highlight receives warm red-dominant scatter halo.
        let halo = out.get_pixel(14, 12).unwrap();
        assert!(
            halo.r > halo.g && halo.g > halo.b && halo.r > 0.01,
            "{halo:?}"
        );

        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn film_scatter_fades_smoothly_over_transparent_background() {
        let effect = FilmScatterEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("threshold", ParamValue::Double(0.3));
        params.insert("intensity", ParamValue::Double(1.5));
        params.insert("radius", ParamValue::Double(0.12));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 22..=26u32 {
            for x in 22..=26u32 {
                src.set_pixel(x, y, Rgba32F::new(2.0, 2.0, 2.0, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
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
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let near = out.get_pixel(28, 24).unwrap();
        let mid = out.get_pixel(32, 24).unwrap();
        let far = out.get_pixel(36, 24).unwrap();
        assert!(
            near.a > mid.a && mid.a > far.a && far.a > 0.0,
            "halo must decay smoothly over alpha: near={near:?} mid={mid:?} far={far:?}"
        );
        assert!(
            near.r * near.a > mid.r * mid.a && mid.r * mid.a > far.r * far.a,
            "premultiplied emission must fall off monotonically"
        );
        assert!(
            mid.r > mid.g && mid.g > mid.b,
            "crimson-amber tint: {mid:?}"
        );
        assert_eq!(out.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);
    }

    #[test]
    fn focal_tilt_keeps_focus_band_sharp_blurs_edges_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FocalTiltEffect;
        let mut id_params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_params, 0.0), None);
        id_params.insert("blur_radius", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );
        id_params.insert("saturation_boost", ParamValue::Double(0.25));
        assert_eq!(effect.is_identity(&id_params, 0.0), None);

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        // High-frequency vertical stripes: x even = white, x odd = black.
        for y in 0..32u32 {
            for x in 0..32u32 {
                let v = if x % 2 == 0 { 1.0 } else { 0.0 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("focus_width", ParamValue::Double(0.12));
        params.insert("falloff", ParamValue::Double(0.15));
        params.insert("blur_radius", ParamValue::Double(0.12));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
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
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Center focus band (y = 16) preserves crisp alternating stripe contrast.
        let center_diff =
            (out.get_pixel(10, 16).unwrap().r - out.get_pixel(11, 16).unwrap().r).abs();
        assert!(center_diff > 0.9, "center diff={center_diff}");
        // Out-of-focus top (y = 30) and bottom (y = 1) blur stripes to mid-grey.
        let top_diff = (out.get_pixel(10, 30).unwrap().r - out.get_pixel(11, 30).unwrap().r).abs();
        let bot_diff = (out.get_pixel(10, 1).unwrap().r - out.get_pixel(11, 1).unwrap().r).abs();
        assert!(
            top_diff < 0.15 && bot_diff < 0.15,
            "top={top_diff} bot={bot_diff}"
        );

        // Radial spot keeps center sharp while blurring far corner.
        params.insert("mode", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        let spot_mid = (out.get_pixel(16, 16).unwrap().r - out.get_pixel(17, 16).unwrap().r).abs();
        let corner = (out.get_pixel(2, 2).unwrap().r - out.get_pixel(3, 2).unwrap().r).abs();
        assert!(
            spot_mid > 0.9 && corner < 0.15,
            "mid={spot_mid} corner={corner}"
        );
    }

    #[test]
    fn hue_isolate_selects_and_shifts_target_hue_while_desaturating_others() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let mut neutral = ParamSet::defaults_from(&HueIsolateEffect.descriptor().params);
        assert_eq!(HueIsolateEffect.is_identity(&neutral, 0.0), None);
        neutral.insert("outside_saturation", ParamValue::Double(1.0));
        assert_eq!(
            HueIsolateEffect.is_identity(&neutral, 0.0),
            Some(IdentityClip::Source)
        );

        let defaults = ParamSet::defaults_from(&HueIsolateEffect.descriptor().params);
        let iso = HueIsolator::from_params(&defaults);
        let red = Rgba32F::new(0.85, 0.08, 0.08, 1.0);
        let blue = Rgba32F::new(0.05, 0.1, 0.85, 1.0);

        let kept_red = iso.apply(red);
        assert!(kept_red.r > 0.75 && kept_red.g < 0.15, "{kept_red:?}");
        let grey_blue = iso.apply(blue);
        assert!(
            (grey_blue.r - grey_blue.g).abs() < 1e-4 && (grey_blue.g - grey_blue.b).abs() < 1e-4,
            "{grey_blue:?}"
        );

        // Hue shift (+120 deg) with outside_saturation=1 rotates red -> green, leaves blue intact.
        let mut shift_p = neutral;
        shift_p.insert("hue_shift", ParamValue::Double(120.0));
        let shifter = HueIsolator::from_params(&shift_p);
        let greened = shifter.apply(red);
        assert!(greened.g > 0.7 && greened.r < 0.15, "{greened:?}");
        let untouched_blue = shifter.apply(blue);
        assert!(untouched_blue.b > 0.75 && untouched_blue.r < 0.1);

        // Transparent and non-finite pixels stay safe.
        assert_eq!(
            iso.apply(Rgba32F::new(1.0, 0.0, 0.0, 0.0)),
            Rgba32F::TRANSPARENT
        );
        let nan = iso.apply(Rgba32F::new(f32::NAN, f32::INFINITY, -2.0, 1.0));
        for c in [nan.r, nan.g, nan.b, nan.a] {
            assert!(c.is_finite() && c >= 0.0, "{nan:?}");
        }
    }

    #[test]
    fn bilateral_smooth_reduces_noise_while_preserving_sharp_edges_and_skin_focus() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = BilateralSmoothEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("radius", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        // 32x32 frame: left half dark noisy (0.12 +/- 0.03), right half bright noisy warm skin
        // tone (0.65, 0.38, 0.24 +/- 0.03), separated by a crisp vertical edge at x = 16.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let sign = if (x + y) % 2 == 0 {
                    0.03_f32
                } else {
                    -0.03_f32
                };
                let px = if x < 16 {
                    Rgba32F::new(0.12 + sign, 0.14 - sign, 0.18 + sign, 1.0)
                } else {
                    Rgba32F::new(0.65 + sign, 0.38 + sign, 0.24 + sign, 1.0)
                };
                src.set_pixel(x, y, px);
            }
        }
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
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

        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("radius", ParamValue::Double(0.04));
        p.insert("edge_threshold", ParamValue::Double(0.18));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // Checkerboard noise inside the flat left & right regions shrinks dramatically.
        let left_ripple = (out.get_pixel(6, 16).unwrap().r - out.get_pixel(7, 16).unwrap().r).abs();
        let right_ripple =
            (out.get_pixel(24, 16).unwrap().r - out.get_pixel(25, 16).unwrap().r).abs();
        assert!(
            left_ripple < 0.015 && right_ripple < 0.015,
            "left={left_ripple} right={right_ripple}"
        );

        // Sharp edge across x = 15 -> 16 stays crisp without halo bleed.
        let edge_step = (out.get_pixel(16, 16).unwrap().r - out.get_pixel(15, 16).unwrap().r).abs();
        assert!(edge_step > 0.45, "edge_step={edge_step}");

        // Skin Focus = 1.0 smooths the warm right half while leaving the cool-grey left untouched.
        p.insert("skin_focus", ParamValue::Double(1.0));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        let cool_ripple = (out.get_pixel(6, 16).unwrap().r - out.get_pixel(7, 16).unwrap().r).abs();
        let skin_ripple =
            (out.get_pixel(24, 16).unwrap().r - out.get_pixel(25, 16).unwrap().r).abs();
        assert!(
            cool_ripple > 0.05 && skin_ripple < 0.015,
            "cool={cool_ripple} skin={skin_ripple}"
        );

        // Large radii (> MAX_BILATERAL_TAPS) must still include +/-1 and mixed parities to prevent comb aliasing.
        for r in [15_u32, 24, 48] {
            let (count, table) = bilateral_tap_table(r);
            assert_eq!(count, MAX_BILATERAL_TAPS);
            assert_eq!(table[0].0, 1, "radius {r} skipped +/-1 neighbor");
            assert!(table.iter().take(count).any(|&(off, _)| off % 2 == 0));
            assert!(table.iter().take(count).any(|&(off, _)| off % 2 == 1));
            for w in table[..count].windows(2) {
                assert!(w[1].0 > w[0].0, "non-monotone offsets for radius {r}");
            }
        }
    }

    #[test]
    fn filmic_curve_compresses_hdr_recovers_zones_desaturates_peaks_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FilmicCurveEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        // Neutral curve parameters with mix = 1.0 also report Identity.
        let mut neutral_p = ParamSet::defaults_from(&effect.descriptor().params);
        neutral_p.insert("toe_strength", ParamValue::Double(0.0));
        neutral_p.insert("shoulder_strength", ParamValue::Double(0.0));
        neutral_p.insert("highlight_desat", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&neutral_p, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(4, 1).unwrap();
        // [0] dark shadow, [1] middle grey, [2] bright saturated HDR highlight, [3] transparent
        src.set_pixel(0, 0, Rgba32F::new(0.04, 0.04, 0.04, 1.0));
        src.set_pixel(1, 0, Rgba32F::new(0.18, 0.18, 0.18, 1.0));
        src.set_pixel(2, 0, Rgba32F::new(6.0, 1.2, 0.4, 1.0));
        src.set_pixel(3, 0, Rgba32F::new(5.0, 5.0, 5.0, 0.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 4, 1),
            rod: RectD::new(0.0, 0.0, 4.0, 1.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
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

        // Full shoulder compresses HDR 6.0 cleanly into SDR range while preserving monotone order.
        let mut hdr_p = ParamSet::defaults_from(&effect.descriptor().params);
        hdr_p.insert("shoulder_strength", ParamValue::Double(1.0));
        hdr_p.insert("white_point", ParamValue::Double(4.0));
        hdr_p.insert("highlight_desat", ParamValue::Double(0.6));
        effect
            .render(&inputs, &mut out, &hdr_p, &ctx, &mut pool)
            .unwrap();

        let sh = out.get_pixel(0, 0).unwrap();
        let mid = out.get_pixel(1, 0).unwrap();
        let hi = out.get_pixel(2, 0).unwrap();
        assert!(
            sh.r < mid.r && mid.r < hi.r,
            "non-monotone: {sh:?} {mid:?} {hi:?}"
        );
        assert!(
            hi.r < 1.3 && hi.b > 0.2,
            "HDR shoulder + highlight desat: {hi:?}"
        );
        assert_eq!(out.get_pixel(3, 0).unwrap(), Rgba32F::TRANSPARENT);

        // Positive shadow recovery lifts pixel 0 noticeably more than high luminance.
        let mut lift_p = neutral_p.clone();
        lift_p.insert("shadows", ParamValue::Double(0.8));
        let mut lifted = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut lifted, &lift_p, &ctx, &mut pool)
            .unwrap();
        assert!(
            lifted.get_pixel(0, 0).unwrap().r > 0.06,
            "shadow recovery must lift dark tones"
        );
    }
}
