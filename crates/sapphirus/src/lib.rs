//! **Bulldog Sapphirus** — Optical glow, procedural lighting, and cinematic optical FX suite.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod anamorphic_streak;
pub mod atmosphere_mist;
pub mod chrome_finish;
pub mod edge_glow;
pub mod heat_haze;
pub mod lens_bokeh;
pub mod light_sweep;
pub mod multi_glow;
pub mod neon_path;
pub mod pixel_sort;
pub mod solarize_curve;
pub mod split_diopter;
pub mod spotlight_beam;
pub use anamorphic_streak::{ANAMORPHIC_STREAK_ID, AnamorphicStreakEffect};
pub use atmosphere_mist::{ATMOSPHERE_MIST_ID, AtmosphereMistEffect};
pub use chrome_finish::{CHROME_FINISH_ID, ChromeFinishEffect};
pub use edge_glow::{EDGE_GLOW_ID, EdgeGlowEffect};
pub use heat_haze::{HEAT_HAZE_ID, HeatHazeEffect};
pub use lens_bokeh::{LENS_BOKEH_ID, LensBokehEffect};
pub use light_sweep::{LIGHT_SWEEP_ID, LightSweepEffect};
pub use multi_glow::{MULTI_GLOW_ID, MultiGlowEffect};
pub use neon_path::{NEON_PATH_ID, NeonPathEffect};
pub use pixel_sort::{PIXEL_SORT_ID, PixelSortEffect};
pub use solarize_curve::{SOLARIZE_CURVE_ID, SolarizeCurveEffect};
pub use split_diopter::{SPLIT_DIOPTER_ID, SplitDiopterEffect};
pub use spotlight_beam::{SPOTLIGHT_BEAM_ID, SpotlightBeamEffect};

use core::f32::consts::TAU;

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, HandleShape, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F, hash_u64,
    normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
    sanitize_f64,
};

/// OpenFX identifier for the Sapphirus Optical Glow effect.
pub const OPTICAL_GLOW_ID: &str = "br.com.bulldog.complements.sapphirus.optical_glow";

/// Linear HDR thresholded optical bloom with additive or screen compositing.
#[derive(Debug, Default)]
pub struct OpticalGlowEffect;

impl OpticalGlowEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 0.85, 0.0, 4.0);
        let radius = params.get_double("radius", 0.025, 0.0, 0.25);
        if intensity <= 1e-6 || radius <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
    }
}

impl EffectPlugin for OpticalGlowEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: OPTICAL_GLOW_ID.to_owned(),
            label: "Bulldog Optical Glow".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Linear-light HDR highlight extraction and soft optical bloom composite."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Linear luminance threshold above which highlights emit glow",
                    0.75,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Optical glow emission gain",
                    0.85,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Radius",
                    "Bloom spread normalized to the shorter frame dimension",
                    0.025,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Tint",
                    "Color multiplier applied to bloom emission",
                    [1.0, 0.96, 0.9, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How glow combines with the source frame",
                    0,
                    &["Add", "Screen"],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.85, 0.0, 4.0);
        if intensity <= 1e-6 {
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
        let threshold = params.get_double("threshold", 0.75, 0.0, 4.0) as f32;
        let intensity = params.get_double("intensity", 0.85, 0.0, 4.0) as f32;
        let radius_norm = params.get_double("radius", 0.025, 0.0, 0.25);
        let [tr, tg, tb, _ta] = params.get_rgba("tint", [1.0, 0.96, 0.9, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 2);

        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        let mut highlights = pool.acquire(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        // Soft-knee linear highlight extraction.
        let extract_res = render_rows_parallel(&mut highlights, ctx.abort, |y, row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, h_px) in s_row.iter().zip(row.iter_mut()) {
                    let clean = s.sanitized();
                    let luma = clean.luma_rec709().max(0.0);
                    let excess = (luma - threshold).max(0.0);
                    let weight = if luma > 1e-5 { excess / luma } else { 0.0 };
                    // Store alpha = 1.0 so gaussian_approx_blur convolves highlight radiance
                    // without unpremultiplying away spatial falloff over transparent regions.
                    *h_px = Rgba32F::new(
                        clean.r.max(0.0) * weight * clean.a,
                        clean.g.max(0.0) * weight * clean.a,
                        clean.b.max(0.0) * weight * clean.a,
                        1.0,
                    );
                }
            }
        });
        if let Err(err) = extract_res {
            pool.release(highlights);
            return Err(err);
        }

        let radius_px = normalized_radius_to_pixels(radius_norm, width, height, MAX_BLUR_RADIUS_PX);
        let mut blurred = pool.acquire(width, height)?;
        let mut scratch = pool.acquire(width, height)?;
        let blur_res = gaussian_approx_blur(
            &highlights,
            &mut blurred,
            &mut scratch,
            radius_px,
            ctx.abort,
        );
        pool.release(highlights);
        pool.release(scratch);
        if let Err(err) = blur_res {
            pool.release(blurred);
            return Err(err);
        }

        output.resize_clear(width, height)?;
        let blur_pixels = blurred.pixels();
        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let (Some(s_row), Some(b_row)) = (
                src_pixels.get(start..start + w_usize),
                blur_pixels.get(start..start + w_usize),
            ) {
                for ((s, b), o) in s_row.iter().zip(b_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    let gr = (b.r * tr * intensity).max(0.0);
                    let gg = (b.g * tg * intensity).max(0.0);
                    let gb = (b.b * tb * intensity).max(0.0);
                    let (base_r, base_g, base_b) = if clean.a <= 1e-6 {
                        (0.0, 0.0, 0.0)
                    } else {
                        (
                            clean.r.max(0.0) * clean.a,
                            clean.g.max(0.0) * clean.a,
                            clean.b.max(0.0) * clean.a,
                        )
                    };
                    let (pre_r, pre_g, pre_b) = if blend_mode == 1 {
                        // HDR-preserving screen blend in premultiplied linear radiance
                        let screen = |a: f32, g: f32| {
                            let sa = safe_clamp_f32(a, 0.0, 1.0);
                            let sg = safe_clamp_f32(g, 0.0, 1.0);
                            let hdr = (a - 1.0).max(0.0) + (g - 1.0).max(0.0);
                            1.0 - (1.0 - sa) * (1.0 - sg) + hdr
                        };
                        (screen(base_r, gr), screen(base_g, gg), screen(base_b, gb))
                    } else {
                        // Physical additive HDR blend
                        (base_r + gr, base_g + gg, base_b + gb)
                    };
                    let glow_alpha = safe_clamp_f32(gr.max(gg).max(gb), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + glow_alpha * (1.0 - clean.a), 0.0, 1.0);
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
        pool.release(blurred);
        comp_res
    }
}

/// OpenFX identifier for the Sapphirus Stray Light effect.
pub const STRAY_LIGHT_ID: &str = "br.com.bulldog.complements.sapphirus.stray_light";

const STRAY_LOBE_COUNT: usize = 4;
const STRAY_PRIMARY: [f64; 4] = [1.0, 0.45, 0.12, 1.0];
const STRAY_SECONDARY: [f64; 4] = [0.95, 0.18, 0.38, 1.0];
const STRAY_BLEND_MODES: [&str; 2] = ["Screen", "Add"];

#[inline]
fn lattice_unit(i: i64, seed: u64, channel: u64) -> f32 {
    let mixed = hash_u64(
        (i as u64)
            ^ hash_u64(seed.wrapping_add(0x2545_f491_4f6c_dd1d))
            ^ hash_u64(channel.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
    );
    ((mixed >> 40) as f32) * (1.0 / 16_777_216.0)
}

#[inline]
fn smooth_noise_1d(t: f64, seed: u64, channel: u64) -> f32 {
    let tc = sanitize_f64(t, 0.0).clamp(-1.0e9, 1.0e9);
    let i0 = tc.floor() as i64;
    let i1 = i0.wrapping_add(1);
    let f = safe_clamp_f32((tc - i0 as f64) as f32, 0.0, 1.0);
    let u = f * f * (3.0 - 2.0 * f);
    let v0 = lattice_unit(i0, seed, channel) * 2.0 - 1.0;
    let v1 = lattice_unit(i1, seed, channel) * 2.0 - 1.0;
    v0 + (v1 - v0) * u
}

#[inline]
fn drift_noise_1d(t: f64, seed: u64, channel: u64) -> f32 {
    let n0 = smooth_noise_1d(t, seed, channel);
    let n1 = smooth_noise_1d(t * 2.13 + 7.3, seed, channel.wrapping_add(101));
    0.68 * n0 + 0.32 * n1
}

#[derive(Debug, Clone, Copy)]
struct StrayLobe {
    cx: f32,
    cy: f32,
    cos_a: f32,
    sin_a: f32,
    inv_rx: f32,
    inv_ry: f32,
    color: [f32; 3],
}

/// Deterministic frame snapshot of procedural stray-light optical lobes in normalized UV space.
#[derive(Debug, Clone, Copy)]
pub struct StrayLightField {
    lobes: [StrayLobe; STRAY_LOBE_COUNT],
    intensity: f32,
    additive: bool,
}

impl StrayLightField {
    /// Builds the optical lobe layout for `frame_time` from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet, frame_time: f64) -> Self {
        let intensity = params.get_double("intensity", 0.55, 0.0, 2.0) as f32;
        let primary = params.get_rgba("primary_color", STRAY_PRIMARY);
        let secondary = params.get_rgba("secondary_color", STRAY_SECONDARY);
        let spread = params.get_double("spread", 0.55, 0.1, 1.5) as f32;
        let drift_speed = params.get_double("drift_speed", 0.04, 0.0, 1.0);
        let additive = params.get_choice("blend_mode", 0, STRAY_BLEND_MODES.len()) == 1;
        let seed = params.get_int("seed", 19, 0, 999_999) as u64;
        let t = sanitize_f64(frame_time, 0.0) * drift_speed;

        let lobes = core::array::from_fn(|idx| {
            let i = idx as i64;
            let base_ch = (idx as u64).wrapping_mul(16).wrapping_add(1);
            let edge = hash_u64(seed ^ ((idx as u64 + 1).wrapping_mul(0x517c_c1b7_2722_0a95))) % 4;
            let along = 0.08 + 0.84 * lattice_unit(i, seed, base_ch);
            let inset = 0.04 + 0.16 * lattice_unit(i, seed, base_ch + 1);
            let (bx, by) = match edge {
                0 => (inset, along),
                1 => (1.0 - inset, along),
                2 => (along, inset),
                _ => (along, 1.0 - inset),
            };

            let cx = bx + 0.28 * drift_noise_1d(t, seed, base_ch + 2);
            let cy = by + 0.28 * drift_noise_1d(t, seed, base_ch + 3);
            let angle = (lattice_unit(i, seed, base_ch + 4)
                + 0.25 * drift_noise_1d(t * 0.7, seed, base_ch + 5))
                * TAU;
            let (sin_a, cos_a) = angle.sin_cos();

            let rx = (spread * (0.35 + 0.35 * lattice_unit(i, seed, base_ch + 6))).max(0.05);
            let ry = (spread * (0.16 + 0.20 * lattice_unit(i, seed, base_ch + 7))).max(0.04);
            let pulse = 0.35 + 0.65 * (0.5 + 0.5 * drift_noise_1d(t * 1.15, seed, base_ch + 8));
            let cmix = safe_clamp_f32(
                lattice_unit(i, seed, base_ch + 9)
                    + 0.20 * drift_noise_1d(t * 0.5, seed, base_ch + 10),
                0.0,
                1.0,
            );
            let weight = 0.55 * pulse;
            let color = [
                (primary[0] + (secondary[0] - primary[0]) * cmix) * weight,
                (primary[1] + (secondary[1] - primary[1]) * cmix) * weight,
                (primary[2] + (secondary[2] - primary[2]) * cmix) * weight,
            ];

            StrayLobe {
                cx,
                cy,
                cos_a,
                sin_a,
                inv_rx: 1.0 / rx,
                inv_ry: 1.0 / ry,
                color,
            }
        });

        Self {
            lobes,
            intensity,
            additive,
        }
    }

    /// Evaluates the linear RGB optical emission at normalized coordinates `(u, v)`.
    #[inline]
    #[must_use]
    pub fn sample_emission(&self, u: f32, v: f32) -> [f32; 3] {
        let su = sanitize_f32(u, 0.5);
        let sv = sanitize_f32(v, 0.5);
        let (mut r, mut g, mut b) = (0.0_f32, 0.0_f32, 0.0_f32);
        for lobe in &self.lobes {
            let dx = su - lobe.cx;
            let dy = sv - lobe.cy;
            let lx = (dx * lobe.cos_a + dy * lobe.sin_a) * lobe.inv_rx;
            let ly = (-dx * lobe.sin_a + dy * lobe.cos_a) * lobe.inv_ry;
            let falloff = (-0.5 * (lx * lx + ly * ly)).exp();
            r += lobe.color[0] * falloff;
            g += lobe.color[1] * falloff;
            b += lobe.color[2] * falloff;
        }
        [
            sanitize_f32(r * self.intensity, 0.0).max(0.0),
            sanitize_f32(g * self.intensity, 0.0).max(0.0),
            sanitize_f32(b * self.intensity, 0.0).max(0.0),
        ]
    }

    /// Composites the stray-light field onto one straight-alpha linear pixel at `(u, v)`.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F, u: f32, v: f32) -> Rgba32F {
        let s = px.sanitized();
        if self.intensity <= 1e-6 {
            return s;
        }
        let [lr, lg, lb] = self.sample_emission(u, v);
        let (sr, sg, sb) = if s.a <= 1e-6 {
            (0.0, 0.0, 0.0)
        } else {
            (s.r.max(0.0), s.g.max(0.0), s.b.max(0.0))
        };

        let (r, g, b) = if self.additive {
            (
                sanitize_f32(sr + lr, 0.0).max(0.0),
                sanitize_f32(sg + lg, 0.0).max(0.0),
                sanitize_f32(sb + lb, 0.0).max(0.0),
            )
        } else {
            let screen = |a: f32, b_ch: f32| {
                let sa = safe_clamp_f32(a, 0.0, 1.0);
                let sb_c = safe_clamp_f32(b_ch, 0.0, 1.0);
                let hdr = (a - 1.0).max(0.0) + (b_ch - 1.0).max(0.0);
                sanitize_f32(1.0 - (1.0 - sa) * (1.0 - sb_c) + hdr, 0.0).max(0.0)
            };
            (screen(sr, lr), screen(sg, lg), screen(sb, lb))
        };

        let leak_luma = safe_clamp_f32(0.2126 * lr + 0.7152 * lg + 0.0722 * lb, 0.0, 1.0);
        let out_a = safe_clamp_f32(s.a + leak_luma * (1.0 - s.a), 0.0, 1.0);
        Rgba32F::new(r, g, b, out_a)
    }
}

/// Procedural animated optical stray-light wash driven by deterministic smooth noise.
#[derive(Debug, Default)]
pub struct StrayLightEffect;

impl EffectPlugin for StrayLightEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: STRAY_LIGHT_ID.to_owned(),
            label: "Bulldog Stray Light".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Procedural drifting optical light wash driven by deterministic noise, composited in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master brightness of the stray light wash (0 = off)",
                    0.55,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "primary_color",
                    "Primary Color",
                    "Dominant optical wash color",
                    STRAY_PRIMARY,
                ),
                ParamDescriptor::rgba(
                    "secondary_color",
                    "Secondary Color",
                    "Secondary chromatic fringe color",
                    STRAY_SECONDARY,
                ),
                ParamDescriptor::double(
                    "spread",
                    "Spread",
                    "Normalized size of the drifting light lobes",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "drift_speed",
                    "Drift Speed",
                    "Rate at which the light lobes drift across frames",
                    0.04,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How stray light combines with the source frame",
                    0,
                    &STRAY_BLEND_MODES,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting lobe positions and animation curves",
                    19,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("intensity", 0.55, 0.0, 2.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let field = StrayLightField::from_params(params, ctx.frame_time);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = field.apply(*s, u, v);
                }
            }
        })
    }
}

/// OpenFX identifier for the Sapphirus Chromatic Split effect.
pub const CHROMATIC_SPLIT_ID: &str = "br.com.bulldog.complements.sapphirus.chromatic_split";

/// Radial lateral chromatic dispersion parameters around a normalized optical center.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaticSplit {
    strength: f32,
    shifts: [f32; 3],
    center: [f32; 2],
    falloff: f32,
}

impl ChromaticSplit {
    /// Reads radial dispersion controls from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        Self {
            strength: params.get_double("strength", 0.015, -0.15, 0.15) as f32,
            shifts: [
                params.get_double("red_shift", 1.0, -2.0, 2.0) as f32,
                params.get_double("green_shift", 0.0, -2.0, 2.0) as f32,
                params.get_double("blue_shift", -1.0, -2.0, 2.0) as f32,
            ],
            center: params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]),
            falloff: params.get_double("falloff", 1.5, 0.5, 4.0) as f32,
        }
    }

    /// Returns `true` when no channel shifts away from the source coordinate.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.strength.abs() <= 1e-6 || self.shifts.iter().all(|s| s.abs() <= 1e-6)
    }

    /// Samples one dispersed linear pixel at normalized pixel-index UV `(u, v)`.
    #[inline]
    #[must_use]
    pub fn sample(&self, src: &LinearFrame, u: f32, v: f32, aspect: f32) -> Rgba32F {
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        let du = sanitize_f32(u, self.center[0]) - self.center[0];
        let dv = sanitize_f32(v, self.center[1]) - self.center[1];
        let rx = du * aspect;
        let r = (rx * rx + dv * dv).sqrt();
        let radial = if r > 1e-6 {
            sanitize_f32(r.powf(self.falloff - 1.0), 0.0)
        } else {
            0.0
        };

        let sample_ch = |shift: f32| {
            let disp = self.strength * shift * radial;
            src.sample_bilinear(u - du * disp, v - dv * disp, true)
        };
        let r_px = sample_ch(self.shifts[0]);
        let g_px = sample_ch(self.shifts[1]);
        let b_px = sample_ch(self.shifts[2]);

        let out_a = safe_clamp_f32(r_px.a.max(g_px.a).max(b_px.a), 0.0, 1.0);
        if out_a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        let inv_a = 1.0 / out_a;
        Rgba32F::new(
            sanitize_f32(r_px.r * r_px.a * inv_a, 0.0).max(0.0),
            sanitize_f32(g_px.g * g_px.a * inv_a, 0.0).max(0.0),
            sanitize_f32(b_px.b * b_px.a * inv_a, 0.0).max(0.0),
            out_a,
        )
    }
}

/// Lateral optical chromatic aberration separating RGB radially around a movable center.
#[derive(Debug, Default)]
pub struct ChromaticSplitEffect;

impl EffectPlugin for ChromaticSplitEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CHROMATIC_SPLIT_ID.to_owned(),
            label: "Bulldog Chromatic Split".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Lateral optical chromatic aberration separating red, green, and blue radially around a movable lens center.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "strength",
                    "Strength",
                    "Master radial dispersion scale (0 = off)",
                    0.015,
                    -0.15,
                    0.15,
                ),
                ParamDescriptor::double(
                    "red_shift",
                    "Red Shift",
                    "Relative radial displacement multiplier for the Red channel",
                    1.0,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "green_shift",
                    "Green Shift",
                    "Relative radial displacement multiplier for the Green channel",
                    0.0,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "blue_shift",
                    "Blue Shift",
                    "Relative radial displacement multiplier for the Blue channel",
                    -1.0,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Optical Center",
                    "Normalized center point with zero chromatic shift",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "falloff",
                    "Radial Falloff",
                    "Exponent shaping dispersion from center toward corners (higher keeps center sharper)",
                    1.5,
                    0.5,
                    4.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        ChromaticSplit::from_params(params)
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
        let split = ChromaticSplit::from_params(params);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if split.is_neutral() {
            return output.copy_from(src);
        }

        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = safe_div_f32(y as f32, max_y, 0.5);
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = safe_div_f32(x as f32, max_x, 0.5);
                *o = split.sample(src, u, v, aspect);
            }
        })
    }
}

/// OpenFX identifier for the Sapphirus Radial Beams effect.
pub const RADIAL_BEAMS_ID: &str = "br.com.bulldog.complements.sapphirus.radial_beams";

/// Hard upper bound on volumetric raymarch samples per pixel (§0.5).
pub const MAX_BEAM_SAMPLES: usize = 64;

const DEFAULT_BEAM_TINT: [f64; 4] = [1.0, 0.94, 0.82, 1.0];
const BEAM_BLEND_MODES: [&str; 2] = ["Add", "Screen"];

/// Linear-light volumetric radial light shafts cast outward from a movable origin.
#[derive(Debug, Default)]
pub struct RadialBeamsEffect;

impl EffectPlugin for RadialBeamsEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: RADIAL_BEAMS_ID.to_owned(),
            label: "Bulldog Radial Beams".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Linear-light volumetric radial light shafts raymarched from bright highlights outward from a movable origin.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "source",
                    "Light Origin",
                    "Normalized coordinate from which volumetric light shafts radiate",
                    [0.5, 0.75],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Linear Rec.709 luminance threshold above which highlights emit shafts",
                    0.55,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Volumetric beam emission strength (0 = off)",
                    1.2,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "length",
                    "Shaft Length",
                    "Fraction of the pixel-to-origin vector accumulated along each ray",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "decay",
                    "Decay",
                    "Exponential falloff along each light shaft (higher extends farther)",
                    0.7,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Beam Tint",
                    "Linear color multiplier applied to the light shafts",
                    DEFAULT_BEAM_TINT,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How volumetric beams composite over the source frame",
                    0,
                    &BEAM_BLEND_MODES,
                ),
                ParamDescriptor::int(
                    "samples",
                    "Ray Samples",
                    "Number of radial march steps per pixel (higher is smoother)",
                    32,
                    4,
                    MAX_BEAM_SAMPLES as i32,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("source", "Light Origin")
                    .with_shape(HandleShape::Circle)
                    .with_color([1.0, 0.85, 0.25, 1.0]),
                OverlayHandle::radius(
                    "length",
                    "Shaft Length",
                    Some("source"),
                    [0.5, 0.75],
                    -45.0,
                    0.45,
                )
                .with_color([1.0, 0.65, 0.18, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.75],
                radius_param: "length".to_owned(),
                radius_scale: 0.45,
                color: [1.0, 0.82, 0.28, 0.68],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.2, 0.0, 4.0);
        let length = params.get_double("length", 0.45, 0.0, 1.0);
        (intensity <= 1e-6 || length <= 1e-6).then_some(IdentityClip::Source)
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
        let [sx, sy] = params.get_point2d("source", [0.5, 0.75], [-0.5, -0.5], [1.5, 1.5]);
        let threshold = params.get_double("threshold", 0.55, 0.0, 4.0) as f32;
        let intensity = params.get_double("intensity", 1.2, 0.0, 4.0) as f32;
        let length = params.get_double("length", 0.45, 0.0, 1.0) as f32;
        let decay = params.get_double("decay", 0.7, 0.05, 1.0) as f32;
        let [tr, tg, tb, _] = params.get_rgba("tint", DEFAULT_BEAM_TINT);
        let screen_blend = params.get_choice("blend_mode", 0, BEAM_BLEND_MODES.len()) == 1;
        let samples = params.get_int("samples", 32, 4, MAX_BEAM_SAMPLES as i32) as usize;

        if intensity <= 1e-6 || length <= 1e-6 {
            return output.copy_from(src);
        }

        // Precompute step-normalized exponential weights once per frame (zero per-pixel powf).
        let mut weights = [0.0_f32; MAX_BEAM_SAMPLES];
        let mut weight_sum = 0.0_f32;
        let inv_n = 1.0 / samples as f32;
        for (k, slot) in weights.iter_mut().take(samples).enumerate() {
            let frac = (k as f32 + 0.5) * inv_n;
            let w = sanitize_f32(decay.powf(frac * 5.0), 0.0).max(0.0);
            *slot = w;
            weight_sum += w;
        }
        let norm = safe_div_f32(intensity, weight_sum, 0.0);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;
        let step_scale = length * inv_n;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let step_u = (sx - u) * step_scale;
                let step_v = (sy - v) * step_scale;
                // Deterministic Interleaved Gradient Noise jitter eliminates stepped banding.
                let dither = (52.982_918_f32
                    * (0.067_110_56_f32 * x as f32 + 0.005_837_15_f32 * y as f32).fract())
                .fract();
                let mut su = u + dither * step_u;
                let mut sv = v + dither * step_v;

                let (mut acc_r, mut acc_g, mut acc_b) = (0.0_f32, 0.0_f32, 0.0_f32);
                for &w in weights.iter().take(samples) {
                    let tap = src.sample_bilinear(su, sv, false);
                    if tap.a > 1e-6 {
                        let luma = tap.luma_rec709().max(0.0);
                        let excess = (luma - threshold).max(0.0);
                        if excess > 1e-6 {
                            let gain = (excess / luma) * tap.a * w;
                            acc_r += tap.r.max(0.0) * gain;
                            acc_g += tap.g.max(0.0) * gain;
                            acc_b += tap.b.max(0.0) * gain;
                        }
                    }
                    su += step_u;
                    sv += step_v;
                }

                let br = sanitize_f32(acc_r * norm * tr, 0.0).max(0.0);
                let bg = sanitize_f32(acc_g * norm * tg, 0.0).max(0.0);
                let bb = sanitize_f32(acc_b * norm * tb, 0.0).max(0.0);

                let clean = s.sanitized();
                let (base_r, base_g, base_b) = if clean.a <= 1e-6 {
                    (0.0, 0.0, 0.0)
                } else {
                    (
                        clean.r.max(0.0) * clean.a,
                        clean.g.max(0.0) * clean.a,
                        clean.b.max(0.0) * clean.a,
                    )
                };
                let (pre_r, pre_g, pre_b) = if screen_blend {
                    let screen = |a: f32, b_ch: f32| {
                        let sa = safe_clamp_f32(a, 0.0, 1.0);
                        let sb = safe_clamp_f32(b_ch, 0.0, 1.0);
                        let hdr = (a - 1.0).max(0.0) + (b_ch - 1.0).max(0.0);
                        1.0 - (1.0 - sa) * (1.0 - sb) + hdr
                    };
                    (screen(base_r, br), screen(base_g, bg), screen(base_b, bb))
                } else {
                    (base_r + br, base_g + bg, base_b + bb)
                };

                let beam_alpha = safe_clamp_f32(br.max(bg).max(bb), 0.0, 1.0);
                let out_a = safe_clamp_f32(clean.a + beam_alpha * (1.0 - clean.a), 0.0, 1.0);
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
        })
    }
}

/// OpenFX identifier for the Sapphirus Star Glint optical diffraction starburst effect.
pub const STAR_GLINT_ID: &str = "br.com.bulldog.complements.sapphirus.star_glint";

const MAX_GLINT_LEN_PX: f32 = 384.0;
const STAR_POINT_MODES: [&str; 3] = ["4-Point", "6-Point", "8-Point"];
const DEFAULT_GLINT_TINT: [f64; 4] = [1.0, 0.96, 0.9, 1.0];

fn kawase_streak_pass(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    step: (f32, f32),
    att: f32,
    dispersion: f32,
    accumulate: bool,
    abort: &dyn bulldog_core::AbortCheck,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    let inv_w = safe_div_f32(1.0, width as f32, 1.0);
    let inv_h = safe_div_f32(1.0, height as f32, 1.0);
    let w1 = att;
    let w2 = att * att;
    let w3 = w2 * att;
    let weights = [1.0_f32, w1, w2, w3];
    let pass_norm = safe_div_f32(1.0, 1.0 + 0.45 * (w1 + w2 + w3), 1.0);
    let (step_u, step_v) = step;
    let disperse = dispersion > 1e-5;
    let r_scale = 1.0 + 0.16 * dispersion;
    let b_scale = 1.0 - 0.16 * dispersion;

    render_rows_parallel(dst, abort, |y, out_row| {
        let v = (y as f32 + 0.5) * inv_h;
        for (x, o) in out_row.iter_mut().enumerate() {
            let u = (x as f32 + 0.5) * inv_w;
            let (mut acc_r, mut acc_g, mut acc_b) = (0.0_f32, 0.0_f32, 0.0_f32);
            for (k, &w) in weights.iter().enumerate() {
                let kf = k as f32;
                if disperse && k > 0 {
                    let sr = src
                        .sample_bilinear(
                            u - step_u * kf * r_scale,
                            v - step_v * kf * r_scale,
                            false,
                        )
                        .r
                        .max(0.0);
                    let sg = src
                        .sample_bilinear(u - step_u * kf, v - step_v * kf, false)
                        .g
                        .max(0.0);
                    let sb = src
                        .sample_bilinear(
                            u - step_u * kf * b_scale,
                            v - step_v * kf * b_scale,
                            false,
                        )
                        .b
                        .max(0.0);
                    acc_r += sr * w;
                    acc_g += sg * w;
                    acc_b += sb * w;
                } else {
                    let s = src.sample_bilinear(u - step_u * kf, v - step_v * kf, false);
                    acc_r += s.r.max(0.0) * w;
                    acc_g += s.g.max(0.0) * w;
                    acc_b += s.b.max(0.0) * w;
                }
            }
            let nr = sanitize_f32(acc_r * pass_norm, 0.0).max(0.0);
            let ng = sanitize_f32(acc_g * pass_norm, 0.0).max(0.0);
            let nb = sanitize_f32(acc_b * pass_norm, 0.0).max(0.0);
            if accumulate {
                *o = Rgba32F::new(o.r + nr, o.g + ng, o.b + nb, 1.0);
            } else {
                *o = Rgba32F::new(nr, ng, nb, 1.0);
            }
        }
    })
}

/// Linear-light optical aperture diffraction starburst with spectral chromatic dispersion.
#[derive(Debug, Default)]
pub struct StarGlintEffect;

impl StarGlintEffect {
    fn glint_padding(rect: RectD, params: &ParamSet) -> f64 {
        let intensity = params.get_double("intensity", 1.2, 0.0, 5.0);
        let length = params.get_double("length", 0.12, 0.0, 0.5);
        if intensity <= 1e-6 || length <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (length * ref_dim).min(f64::from(MAX_GLINT_LEN_PX))
    }
}

impl EffectPlugin for StarGlintEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: STAR_GLINT_ID.to_owned(),
            label: "Bulldog Star Glint".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Optical aperture diffraction starburst casting symmetric light spikes with spectral chromatic dispersion from bright highlights.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Linear luminance threshold above which highlights emit diffraction spikes",
                    0.72,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Overall starburst emission gain (0 = off)",
                    1.2,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "length",
                    "Spike Length",
                    "Half-length of each diffraction spike normalized to the shorter frame dimension",
                    0.12,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::choice(
                    "points",
                    "Star Points",
                    "Number of diffraction star spikes around each specular highlight",
                    1,
                    &STAR_POINT_MODES,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Angle",
                    "Rotation angle of the diffraction star axes in degrees",
                    15.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "dispersion",
                    "Spectral Dispersion",
                    "Prismatic wavelength spread along each diffraction spike",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "tint",
                    "Tint",
                    "Linear color multiplier applied to starburst emission",
                    DEFAULT_GLINT_TINT,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How diffraction spikes composite over the source frame",
                    0,
                    &BEAM_BLEND_MODES,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.2, 0.0, 5.0);
        let length = params.get_double("length", 0.12, 0.0, 0.5);
        (intensity <= 1e-6 || length <= 1e-6).then_some(IdentityClip::Source)
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::glint_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::glint_padding(render_window, params);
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
        let threshold = params.get_double("threshold", 0.72, 0.0, 4.0) as f32;
        let intensity = params.get_double("intensity", 1.2, 0.0, 5.0) as f32;
        let length_norm = params.get_double("length", 0.12, 0.0, 0.5) as f32;
        let points_choice = params.get_choice("points", 1, STAR_POINT_MODES.len());
        let angle_rad = (params.get_double("angle_deg", 15.0, -180.0, 180.0) as f32).to_radians();
        let dispersion = params.get_double("dispersion", 0.35, 0.0, 1.0) as f32;
        let [tr, tg, tb, _] = params.get_rgba("tint", DEFAULT_GLINT_TINT);
        let screen_blend = params.get_choice("blend_mode", 0, BEAM_BLEND_MODES.len()) == 1;

        if intensity <= 1e-6 || length_norm <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        let min_dim = (width as f32).min(height as f32);
        let length_px = (length_norm * min_dim).clamp(0.0, MAX_GLINT_LEN_PX);
        if length_px < 0.5 {
            return output.copy_from(src);
        }

        let ray_count: usize = match points_choice {
            0 => 4,
            2 => 8,
            _ => 6,
        };
        let passes: u32 = if length_px <= 63.0 { 3 } else { 4 };
        let total_steps = (4_u32.pow(passes) - 1) as f32;
        let base_step = (length_px / total_steps).max(0.5);
        let per_step_decay = 0.04_f32.powf(1.0 / total_steps);

        let mut hi = pool.acquire(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        // Stage 1: Extract linear thresholded highlight radiance (alpha = 1.0 for clean filtering).
        let hi_res = render_rows_parallel(&mut hi, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                let p = s.sanitized();
                if p.a <= 1e-6 {
                    *o = Rgba32F::new(0.0, 0.0, 0.0, 1.0);
                    continue;
                }
                let luma = p.luma_rec709().max(0.0);
                let excess = (luma - threshold).max(0.0);
                if excess <= 1e-6 {
                    *o = Rgba32F::new(0.0, 0.0, 0.0, 1.0);
                } else {
                    let gain = (excess / luma) * p.a;
                    *o = Rgba32F::new(
                        sanitize_f32(p.r.max(0.0) * gain, 0.0).max(0.0),
                        sanitize_f32(p.g.max(0.0) * gain, 0.0).max(0.0),
                        sanitize_f32(p.b.max(0.0) * gain, 0.0).max(0.0),
                        1.0,
                    );
                }
            }
        });
        if let Err(err) = hi_res {
            pool.release(hi);
            return Err(err);
        }

        let mut ping = match pool.acquire(width, height) {
            Ok(f) => f,
            Err(err) => {
                pool.release(hi);
                return Err(err);
            }
        };
        let mut pong = match pool.acquire(width, height) {
            Ok(f) => f,
            Err(err) => {
                pool.release(hi);
                pool.release(ping);
                return Err(err);
            }
        };
        let mut accum = match pool.acquire(width, height) {
            Ok(f) => f,
            Err(err) => {
                pool.release(hi);
                pool.release(ping);
                pool.release(pong);
                return Err(err);
            }
        };
        accum.pixels_mut().fill(Rgba32F::new(0.0, 0.0, 0.0, 1.0));

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Stage 2: Multi-pass Kawase exponential directional convolution per diffraction ray.
        let mut streak_res = Ok(());
        'rays: for ray in 0..ray_count {
            let theta = angle_rad + TAU * (ray as f32) / (ray_count as f32);
            let (sin_t, cos_t) = theta.sin_cos();

            for p in 0..passes {
                let stride_mul = 4_u32.pow(p) as f32;
                let step_px = base_step * stride_mul;
                let step = (cos_t * step_px * inv_w, sin_t * step_px * inv_h);
                let att = per_step_decay.powf(stride_mul);
                let is_last = p + 1 == passes;

                let res = if p == 0 {
                    kawase_streak_pass(&hi, &mut ping, step, att, dispersion, false, ctx.abort)
                } else if is_last {
                    let read_buf = if p % 2 == 1 { &ping } else { &pong };
                    kawase_streak_pass(read_buf, &mut accum, step, att, dispersion, true, ctx.abort)
                } else if p % 2 == 1 {
                    kawase_streak_pass(&ping, &mut pong, step, att, dispersion, false, ctx.abort)
                } else {
                    kawase_streak_pass(&pong, &mut ping, step, att, dispersion, false, ctx.abort)
                };
                if let Err(err) = res {
                    streak_res = Err(err);
                    break 'rays;
                }
            }
        }
        pool.release(hi);
        pool.release(ping);
        pool.release(pong);
        if let Err(err) = streak_res {
            pool.release(accum);
            return Err(err);
        }

        if let Err(err) = output.resize_clear(width, height) {
            pool.release(accum);
            return Err(err);
        }

        // Stage 3: Composite linear diffraction starburst over source with alpha preservation.
        let gain_scale = safe_div_f32(intensity, (ray_count as f32 * 0.5).sqrt(), intensity);
        let accum_pixels = accum.pixels();
        let comp_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            let Some(a_row) = accum_pixels.get(start..start + w_usize) else {
                return;
            };
            for ((s, g), o) in s_row.iter().zip(a_row.iter()).zip(out_row.iter_mut()) {
                let gr = sanitize_f32(g.r.max(0.0) * gain_scale * tr, 0.0).max(0.0);
                let gg = sanitize_f32(g.g.max(0.0) * gain_scale * tg, 0.0).max(0.0);
                let gb = sanitize_f32(g.b.max(0.0) * gain_scale * tb, 0.0).max(0.0);

                let clean = s.sanitized();
                let (base_r, base_g, base_b) = if clean.a <= 1e-6 {
                    (0.0, 0.0, 0.0)
                } else {
                    (
                        clean.r.max(0.0) * clean.a,
                        clean.g.max(0.0) * clean.a,
                        clean.b.max(0.0) * clean.a,
                    )
                };
                let (pre_r, pre_g, pre_b) = if screen_blend {
                    let screen = |a: f32, b_ch: f32| {
                        let sa = safe_clamp_f32(a, 0.0, 1.0);
                        let sb = safe_clamp_f32(b_ch, 0.0, 1.0);
                        let hdr = (a - 1.0).max(0.0) + (b_ch - 1.0).max(0.0);
                        1.0 - (1.0 - sa) * (1.0 - sb) + hdr
                    };
                    (screen(base_r, gr), screen(base_g, gg), screen(base_b, gb))
                } else {
                    (base_r + gr, base_g + gg, base_b + gb)
                };

                let glint_alpha = safe_clamp_f32(gr.max(gg).max(gb), 0.0, 1.0);
                let out_a = safe_clamp_f32(clean.a + glint_alpha * (1.0 - clean.a), 0.0, 1.0);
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
        });
        pool.release(accum);
        comp_res
    }
}

/// Returns static descriptors for every plugin in the Sapphirus suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// OpenFX identifier for the Sapphirus Procedural Flare effect.
pub const PROCEDURAL_FLARE_ID: &str = "br.com.bulldog.complements.sapphirus.procedural_flare";

const PROCEDURAL_FLARE_GHOSTS: usize = 9;
const DEFAULT_FLARE_COLOR: [f64; 4] = [1.0, 0.88, 0.72, 1.0];

#[derive(Clone, Copy)]
struct FlareGhost {
    cx: f32,
    cy: f32,
    radius: f32,
    softness: f32,
    ring_mix: f32,
    weight: f32,
    tint: [f32; 3],
    disp_shift: f32,
}

#[inline]
fn smoothstep01(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn polygon_radial_distance(dx: f32, dy: f32, blades: f32, rot: f32) -> f32 {
    let r = (dx * dx + dy * dy).sqrt();
    if r <= 1e-6 {
        return 0.0;
    }
    let seg = safe_div_f32(TAU, blades, TAU / 6.0);
    let ang = (dy.atan2(dx) + rot + 0.5 * seg).rem_euclid(seg) - 0.5 * seg;
    r * ang.cos()
}

impl FlareGhost {
    #[inline]
    fn evaluate_channel(
        &self,
        px: f32,
        py: f32,
        axis_dir: [f32; 2],
        ch_offset: f32,
        blades: f32,
        rot: f32,
    ) -> f32 {
        let gx = self.cx + axis_dir[0] * self.disp_shift * ch_offset;
        let gy = self.cy + axis_dir[1] * self.disp_shift * ch_offset;
        let dx = px - gx;
        let dy = py - gy;
        let bound = self.radius + self.softness;
        if dx.abs() > bound || dy.abs() > bound {
            return 0.0;
        }
        let d = polygon_radial_distance(dx, dy, blades, rot);
        if d >= bound {
            return 0.0;
        }
        let fill = 1.0 - smoothstep01((self.radius - self.softness).max(0.0), bound, d);
        let inner_r = self.radius * 0.78;
        let rim = smoothstep01((inner_r - self.softness).max(0.0), self.radius, d) * fill;
        let shaped = fill * (1.0 - 0.65 * self.ring_mix) + rim * (0.85 * self.ring_mix);
        shaped * self.weight
    }
}

/// Fully analytical procedural optical lens flare with core glow, anamorphic streak,
/// spectral diffraction ring, and polygonal aperture ghosts along the optical axis.
#[derive(Debug, Default)]
pub struct ProceduralFlareEffect;

impl EffectPlugin for ProceduralFlareEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PROCEDURAL_FLARE_ID.to_owned(),
            label: "Bulldog Procedural Flare".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Analytical optical lens flare with core bloom, anamorphic streak, diffraction ring, and polygonal aperture ghosts in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "source",
                    "Light Source",
                    "Normalized position of the primary flare source",
                    [0.28, 0.72],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "pivot",
                    "Optical Pivot",
                    "Lens optical center through which aperture ghosts reflect",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master linear emission strength of the flare (0 = off)",
                    0.85,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Overall size multiplier for core, halo ring, and aperture ghosts",
                    1.0,
                    0.2,
                    3.0,
                ),
                ParamDescriptor::double(
                    "streak_strength",
                    "Anamorphic Streak",
                    "Intensity of the horizontal optical streak through the light source",
                    0.65,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "ghost_intensity",
                    "Aperture Ghosts",
                    "Intensity of polygonal diaphragm reflections along the optical axis",
                    0.65,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::int(
                    "aperture_blades",
                    "Aperture Blades",
                    "Number of diaphragm blades shaping polygonal lens ghosts",
                    6,
                    5,
                    8,
                ),
                ParamDescriptor::double(
                    "chromatic_dispersion",
                    "Chromatic Dispersion",
                    "Spectral R/G/B separation on the diffraction ring and lens ghosts",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Flare Color",
                    "Primary linear light source tint",
                    DEFAULT_FLARE_COLOR,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How flare light composites with the source image",
                    0,
                    &["Add", "Screen"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed varying ghost spacing, sizing, and coating tint",
                    19,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(
            OverlaySpec::segment(
                OverlayHandle::new("source", "Flare Source")
                    .with_shape(HandleShape::Circle)
                    .with_color([1.0, 0.85, 0.22, 1.0]),
                OverlayHandle::new("pivot", "Optical Pivot")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                [1.0, 0.85, 0.35, 0.75],
                true,
            )
            .with_handle(
                OverlayHandle::radius(
                    "scale",
                    "Flare Scale",
                    Some("source"),
                    [0.28, 0.72],
                    0.0,
                    0.12,
                )
                .with_color([1.0, 0.65, 0.18, 1.0]),
            )
            .with_guide(OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.28, 0.72],
                radius_param: "scale".to_owned(),
                radius_scale: 0.12,
                color: [1.0, 0.82, 0.25, 0.65],
                dashed: true,
            }),
        )
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("intensity", 0.85, 0.0, 3.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let intensity = params.get_double("intensity", 0.85, 0.0, 3.0) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let [src_u, src_v] = params.get_point2d("source", [0.28, 0.72], [-0.5, -0.5], [1.5, 1.5]);
        let [piv_u, piv_v] = params.get_point2d("pivot", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let scale = params.get_double("scale", 1.0, 0.2, 3.0) as f32;
        let streak_strength = params.get_double("streak_strength", 0.65, 0.0, 2.0) as f32;
        let ghost_intensity = params.get_double("ghost_intensity", 0.65, 0.0, 2.0) as f32;
        let blades = params.get_int("aperture_blades", 6, 5, 8) as f32;
        let dispersion = params.get_double("chromatic_dispersion", 0.45, 0.0, 1.0) as f32;
        let [cr, cg, cb, _] = params.get_rgba("color", DEFAULT_FLARE_COLOR);
        let screen_blend = params.get_choice("blend_mode", 0, 2) == 1;
        let seed = params.get_int("seed", 19, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let sx = src_u * aspect;
        let sy = src_v;
        let px_piv = piv_u * aspect;
        let py_piv = piv_v;
        let axis_x = px_piv - sx;
        let axis_y = py_piv - sy;
        let axis_len = (axis_x * axis_x + axis_y * axis_y).sqrt();
        let (axis_dir_x, axis_dir_y) = if axis_len > 1e-5 {
            (axis_x / axis_len, axis_y / axis_len)
        } else {
            (1.0, 0.0)
        };

        // Precompute bounded deterministic aperture ghosts along the optical axis (zero heap alloc).
        let base_t: [f32; PROCEDURAL_FLARE_GHOSTS] =
            [0.36, 0.58, 0.82, 1.18, 1.42, 1.68, 1.94, 2.18, 2.46];
        let base_r: [f32; PROCEDURAL_FLARE_GHOSTS] = [
            0.024, 0.042, 0.018, 0.032, 0.068, 0.028, 0.092, 0.052, 0.115,
        ];
        let mut ghosts = [FlareGhost {
            cx: 0.0,
            cy: 0.0,
            radius: 0.01,
            softness: 0.005,
            ring_mix: 0.0,
            weight: 0.0,
            tint: [1.0, 1.0, 1.0],
            disp_shift: 0.0,
        }; PROCEDURAL_FLARE_GHOSTS];

        let hash_unit = |salt: u64| -> f32 {
            let h = hash_u64(seed.wrapping_mul(0x9e37_79b9).wrapping_add(salt));
            ((h >> 40) as f32) * (1.0 / 16_777_216.0)
        };

        for (i, slot) in ghosts.iter_mut().enumerate() {
            let h0 = hash_unit((i as u64 + 1) * 17);
            let h1 = hash_unit((i as u64 + 1) * 31);
            let h2 = hash_unit((i as u64 + 1) * 53);
            let t_pos = base_t.get(i).copied().unwrap_or(1.0) + (h0 - 0.5) * 0.12;
            let rad = base_r.get(i).copied().unwrap_or(0.04) * (0.82 + 0.36 * h1) * scale;
            // Alternate warm amber, cyan, and magenta anti-reflective lens coatings.
            let tint = match i % 3 {
                0 => [0.65 + 0.35 * cr, 0.85 + 0.15 * cg, 1.0],
                1 => [1.0, 0.72 + 0.25 * cg, 0.45 + 0.2 * cb],
                _ => [0.55 + 0.25 * cr, 1.0, 0.78 + 0.2 * cb],
            };
            *slot = FlareGhost {
                cx: sx + axis_x * t_pos,
                cy: sy + axis_y * t_pos,
                radius: rad.max(0.004),
                softness: (rad * 0.18).max(0.003),
                ring_mix: if i % 2 == 0 { 0.85 } else { 0.25 + 0.35 * h2 },
                weight: ghost_intensity
                    * (0.11 + 0.12 * (1.0 - (t_pos - 1.35).abs() * 0.35).max(0.2)),
                tint,
                disp_shift: dispersion * rad * 0.24,
            };
        }

        let core_r = (0.045 * scale).max(0.005);
        let inv_core_r2 = safe_div_f32(1.0, core_r * core_r, 1.0);
        let halo_r = (0.16 * scale).max(0.01);
        let inv_halo_r = safe_div_f32(1.0, halo_r, 1.0);
        let ring_r = 0.24 * scale;
        let inv_ring_w = safe_div_f32(1.0, (0.022 * scale).max(0.004), 1.0);
        let ring_disp = 0.022 * scale * dispersion;
        let streak_w = (0.55 * scale).max(0.02);
        let streak_h = (0.009 * scale).max(0.002);
        let inv_streak_w = safe_div_f32(1.0, streak_w, 1.0);
        let inv_streak_h = safe_div_f32(1.0, streak_h, 1.0);
        let blade_rot = (seed % 360) as f32 * 0.017_453_3;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let dx = px - sx;
                let dy = py - sy;
                let r2 = dx * dx + dy * dy;
                let r = r2.sqrt();

                // 1. Hot specular core + smooth inverse-power bloom + aperture diffraction spikes.
                let core = (-r2 * inv_core_r2).exp() * 1.45;
                let rn = r * inv_halo_r;
                let halo = 0.36 / (1.0 + rn * rn * (1.0 + 0.35 * rn));
                let theta = dy.atan2(dx);
                let spike_lobe = (theta * blades + blade_rot).cos().abs().powf(14.0);
                let spikes = spike_lobe * (0.28 / (1.0 + rn * 2.4)) * (-rn * 0.9).exp();

                let primary = core + halo + spikes;
                let mut er = cr * primary;
                let mut eg = cg * primary;
                let mut eb = cb * primary;

                // 2. Anamorphic horizontal streak with subtle cool optical coating.
                if streak_strength > 1e-5 {
                    let sy_fall = (-dy.abs() * inv_streak_h).exp();
                    let sx_n = dx * inv_streak_w;
                    let streak = sy_fall / (1.0 + sx_n * sx_n) * 0.55 * streak_strength;
                    er += (0.55 * cr + 0.25) * streak;
                    eg += (0.75 * cg + 0.20) * streak;
                    eb += (0.85 * cb + 0.35) * streak;
                }

                // 3. Spectral diffraction ring around the light source.
                let dr_r = ((r - (ring_r + ring_disp)) * inv_ring_w).powi(2);
                let dr_g = ((r - ring_r) * inv_ring_w).powi(2);
                let dr_b = ((r - (ring_r - ring_disp)) * inv_ring_w).powi(2);
                er += (-dr_r).exp() * 0.14 * cr;
                eg += (-dr_g).exp() * 0.14 * cg;
                eb += (-dr_b).exp() * 0.14 * cb;

                // 4. Polygonal aperture ghosts along the optical axis.
                if ghost_intensity > 1e-5 {
                    let axis_dir = [axis_dir_x, axis_dir_y];
                    for ghost in &ghosts {
                        if dispersion <= 1e-4 {
                            let g =
                                ghost.evaluate_channel(px, py, axis_dir, 0.0, blades, blade_rot);
                            if g > 0.0 {
                                er += g * ghost.tint[0];
                                eg += g * ghost.tint[1];
                                eb += g * ghost.tint[2];
                            }
                        } else {
                            let gr =
                                ghost.evaluate_channel(px, py, axis_dir, 1.0, blades, blade_rot);
                            let gg =
                                ghost.evaluate_channel(px, py, axis_dir, 0.0, blades, blade_rot);
                            let gb =
                                ghost.evaluate_channel(px, py, axis_dir, -1.0, blades, blade_rot);
                            er += gr * ghost.tint[0];
                            eg += gg * ghost.tint[1];
                            eb += gb * ghost.tint[2];
                        }
                    }
                }

                er = sanitize_f32(er * intensity, 0.0).max(0.0);
                eg = sanitize_f32(eg * intensity, 0.0).max(0.0);
                eb = sanitize_f32(eb * intensity, 0.0).max(0.0);

                let clean = s.sanitized();
                // Zero-out invisible RGB on fully transparent pixels before compositing.
                let base_r = if clean.a > 1e-6 { clean.r } else { 0.0 };
                let base_g = if clean.a > 1e-6 { clean.g } else { 0.0 };
                let base_b = if clean.a > 1e-6 { clean.b } else { 0.0 };

                let (or, og, ob) = if screen_blend {
                    (
                        base_r + er * (1.0 - safe_clamp_f32(base_r, 0.0, 1.0)),
                        base_g + eg * (1.0 - safe_clamp_f32(base_g, 0.0, 1.0)),
                        base_b + eb * (1.0 - safe_clamp_f32(base_b, 0.0, 1.0)),
                    )
                } else {
                    (base_r + er, base_g + eg, base_b + eb)
                };

                let emit_a = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                *o = Rgba32F::new(or, og, ob, out_a);
            }
        })
    }
}

/// OpenFX identifier for the Sapphirus Electric Arc procedural discharge effect.
pub const ELECTRIC_ARC_ID: &str = "br.com.bulldog.complements.sapphirus.electric_arc";

const MAX_ARC_SEGMENTS: usize = 320;
const MAIN_SUBDIV_LEVELS: usize = 4; // 16 segments per main bolt
const BRANCH_SUBDIV_LEVELS: usize = 3; // 8 segments per fork
const DEFAULT_ARC_COLOR: [f64; 4] = [0.35, 0.65, 1.0, 1.0];

#[derive(Clone, Copy)]
struct ArcSegment {
    ax: f32,
    ay: f32,
    abx: f32,
    aby: f32,
    inv_ab_len2: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    core_scale: f32,
    weight: f32,
}

#[allow(clippy::too_many_arguments)]
fn push_displaced_polyline(
    out: &mut Vec<ArcSegment>,
    p0: [f32; 2],
    p1: [f32; 2],
    levels: usize,
    jaggedness: f32,
    core_scale: f32,
    weight: f32,
    halo_r: f32,
    rng: &mut DeterministicRng,
) -> Vec<[f32; 2]> {
    let seg_count = 1usize << levels;
    let mut pts = Vec::with_capacity(seg_count + 1);
    pts.push(p0);
    pts.push(p1);

    let mut amp = jaggedness;
    for _ in 0..levels {
        let mut next = Vec::with_capacity(pts.len() * 2 - 1);
        for pair in pts.windows(2) {
            let Some(&a) = pair.first() else {
                continue;
            };
            let Some(&b) = pair.get(1) else {
                continue;
            };
            next.push(a);
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len = (dx * dx + dy * dy).sqrt();
            let (nx, ny) = if len > 1e-6 {
                (-dy / len, dx / len)
            } else {
                (0.0, 1.0)
            };
            let disp = rng.range_f32(-1.0, 1.0) * len * amp;
            next.push([
                0.5 * (a[0] + b[0]) + nx * disp,
                0.5 * (a[1] + b[1]) + ny * disp,
            ]);
        }
        if let Some(&last) = pts.last() {
            next.push(last);
        }
        pts = next;
        amp *= 0.68;
    }

    for pair in pts.windows(2) {
        if out.len() >= MAX_ARC_SEGMENTS {
            break;
        }
        let Some(&a) = pair.first() else {
            continue;
        };
        let Some(&b) = pair.get(1) else {
            continue;
        };
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let ab_len2 = abx * abx + aby * aby;
        let inv_ab_len2 = if ab_len2 > 1e-10 { 1.0 / ab_len2 } else { 0.0 };
        out.push(ArcSegment {
            ax: a[0],
            ay: a[1],
            abx,
            aby,
            inv_ab_len2,
            min_x: a[0].min(b[0]) - halo_r,
            max_x: a[0].max(b[0]) + halo_r,
            min_y: a[1].min(b[1]) - halo_r,
            max_y: a[1].max(b[1]) + halo_r,
            core_scale,
            weight,
        });
    }
    pts
}

/// Deterministic procedural electrical discharge arcs between two normalized endpoints
/// with bounded midpoint displacement, forked branches, and linear plasma glow.
#[derive(Debug, Default)]
pub struct ElectricArcEffect;

impl EffectPlugin for ElectricArcEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ELECTRIC_ARC_ID.to_owned(),
            label: "Bulldog Electric Arc".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Deterministic procedural electrical arcs between two normalized endpoints with midpoint displacement, branches, and linear plasma glow.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "start",
                    "Start Point",
                    "Normalized origin endpoint of the electrical discharge",
                    [0.18, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "end",
                    "End Point",
                    "Normalized destination endpoint of the electrical discharge",
                    [0.82, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master linear emission brightness of the plasma arc (0 = off)",
                    1.2,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::int(
                    "bolt_count",
                    "Bolt Count",
                    "Number of simultaneous main discharge channels",
                    2,
                    1,
                    6,
                ),
                ParamDescriptor::double(
                    "jaggedness",
                    "Jaggedness",
                    "Midpoint displacement amplitude controlling bolt cragginess",
                    0.22,
                    0.0,
                    0.6,
                ),
                ParamDescriptor::int(
                    "branches",
                    "Branch Forks",
                    "Number of secondary forked side-arcs spawned from main bolts",
                    4,
                    0,
                    12,
                ),
                ParamDescriptor::double(
                    "core_width",
                    "Core Width",
                    "Normalized radius of the white-hot plasma filament core",
                    0.004,
                    0.001,
                    0.025,
                ),
                ParamDescriptor::double(
                    "glow_spread",
                    "Corona Glow",
                    "Normalized radius of the colored outer plasma corona",
                    0.032,
                    0.004,
                    0.12,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Flicker Speed",
                    "Re-strike animation cadence over timeline time",
                    12.0,
                    0.0,
                    60.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Corona Color",
                    "Linear color of the outer electrical plasma glow",
                    DEFAULT_ARC_COLOR,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting arc topology and branch forks",
                    17,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(
            OverlaySpec::segment(
                OverlayHandle::new("start", "Arc Start")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.35, 0.85, 1.0, 1.0]),
                OverlayHandle::new("end", "Arc End")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.65, 0.55, 1.0, 1.0]),
                [0.45, 0.80, 1.0, 0.90],
                true,
            )
            .with_group_move("Move Arc"),
        )
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("intensity", 1.2, 0.0, 4.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let intensity = params.get_double("intensity", 1.2, 0.0, 4.0) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let [su, sv] = params.get_point2d("start", [0.18, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let [eu, ev] = params.get_point2d("end", [0.82, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let bolt_count = params.get_int("bolt_count", 2, 1, 6) as usize;
        let jaggedness = params.get_double("jaggedness", 0.22, 0.0, 0.6) as f32;
        let branches = params.get_int("branches", 4, 0, 12) as usize;
        let core_w = params.get_double("core_width", 0.004, 0.001, 0.025) as f32;
        let glow_r =
            (params.get_double("glow_spread", 0.032, 0.004, 0.12) as f32).max(core_w * 2.0);
        let speed = params.get_double("speed", 12.0, 0.0, 60.0) as f32;
        let [cr, cg, cb, _] = params.get_rgba("color", DEFAULT_ARC_COLOR);
        let seed = params.get_int("seed", 17, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let p_start = [su * aspect, sv];
        let p_end = [eu * aspect, ev];
        let bolt_dx = p_end[0] - p_start[0];
        let bolt_dy = p_end[1] - p_start[1];
        let bolt_len = (bolt_dx * bolt_dx + bolt_dy * bolt_dy).sqrt();

        // Quantize timeline time into deterministic re-strike ticks.
        let t_clean = sanitize_f64(ctx.frame_time, 0.0);
        let step_key = if speed <= 1e-4 {
            0u64
        } else {
            ((t_clean * f64::from(speed) * 0.25).floor() as i64) as u64
        };

        let mut segments = Vec::with_capacity(MAX_ARC_SEGMENTS);
        let mut anchor_vertices: Vec<[f32; 2]> = Vec::new();
        for b in 0..bolt_count {
            let mut rng =
                DeterministicRng::new(step_key, seed, (b as u64 + 1).wrapping_mul(0x9e37));
            let weight = if b == 0 {
                1.0
            } else {
                rng.range_f32(0.55, 0.85)
            };
            let core_scale = if b == 0 { 1.0 } else { 0.72 };
            let pts = push_displaced_polyline(
                &mut segments,
                p_start,
                p_end,
                MAIN_SUBDIV_LEVELS,
                jaggedness * (1.0 + 0.15 * b as f32),
                core_scale,
                weight,
                glow_r,
                &mut rng,
            );
            if b == 0 {
                anchor_vertices = pts;
            }
        }

        if branches > 0 && anchor_vertices.len() > 2 && bolt_len > 1e-4 {
            let main_ang = bolt_dy.atan2(bolt_dx);
            for br in 0..branches {
                if segments.len() >= MAX_ARC_SEGMENTS {
                    break;
                }
                let mut rng =
                    DeterministicRng::new(step_key, seed, (br as u64 + 101).wrapping_mul(0x517c));
                let v_idx = 1 + (rng.next_u64() as usize % (anchor_vertices.len() - 2));
                let Some(&origin) = anchor_vertices.get(v_idx) else {
                    continue;
                };
                let side = if br % 2 == 0 { 1.0 } else { -1.0 };
                let fork_ang = main_ang + side * rng.range_f32(0.32, 0.95);
                let fork_len = bolt_len * rng.range_f32(0.14, 0.34);
                let tip = [
                    origin[0] + fork_ang.cos() * fork_len,
                    origin[1] + fork_ang.sin() * fork_len,
                ];
                let _ = push_displaced_polyline(
                    &mut segments,
                    origin,
                    tip,
                    BRANCH_SUBDIV_LEVELS,
                    jaggedness * 1.15,
                    0.55,
                    rng.range_f32(0.35, 0.65),
                    glow_r * 0.8,
                    &mut rng,
                );
            }
        }

        let inv_core_r2 = safe_div_f32(1.0, core_w * core_w, 1.0);
        let inv_glow_r2 = safe_div_f32(1.0, glow_r * glow_r, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            let mut active = [0usize; MAX_ARC_SEGMENTS];
            let mut active_len = 0usize;
            for (i, seg) in segments.iter().enumerate() {
                if py >= seg.min_y
                    && py <= seg.max_y
                    && let Some(slot) = active.get_mut(active_len)
                {
                    *slot = i;
                    active_len += 1;
                }
            }

            if active_len == 0 {
                out_row.copy_from_slice(s_row);
                return;
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let mut core_acc = 0.0_f32;
                let mut glow_acc = 0.0_f32;

                for &idx in active.iter().take(active_len) {
                    let Some(seg) = segments.get(idx) else {
                        continue;
                    };
                    if px < seg.min_x || px > seg.max_x {
                        continue;
                    }
                    let apx = px - seg.ax;
                    let apy = py - seg.ay;
                    let proj = if seg.inv_ab_len2 > 0.0 {
                        safe_clamp_f32((apx * seg.abx + apy * seg.aby) * seg.inv_ab_len2, 0.0, 1.0)
                    } else {
                        0.0
                    };
                    let dx = apx - seg.abx * proj;
                    let dy = apy - seg.aby * proj;
                    let d2 = dx * dx + dy * dy;

                    let glow_n = d2 * inv_glow_r2;
                    if glow_n < 1.0 {
                        let falloff = 1.0 - glow_n;
                        glow_acc += falloff * falloff * falloff * seg.weight;
                        let core_n = d2 * inv_core_r2 / (seg.core_scale * seg.core_scale).max(0.1);
                        if core_n < 12.0 {
                            core_acc += (-core_n).exp() * seg.weight;
                        }
                    }
                }

                if glow_acc <= 1e-6 && core_acc <= 1e-6 {
                    *o = *s;
                    continue;
                }

                let er = sanitize_f32((core_acc * 1.4 + glow_acc * 0.9 * cr) * intensity, 0.0);
                let eg = sanitize_f32((core_acc * 1.38 + glow_acc * 0.9 * cg) * intensity, 0.0);
                let eb = sanitize_f32((core_acc * 1.45 + glow_acc * 0.9 * cb) * intensity, 0.0);
                let clean = s.sanitized();
                let base_r = if clean.a > 1e-6 { clean.r } else { 0.0 };
                let base_g = if clean.a > 1e-6 { clean.g } else { 0.0 };
                let base_b = if clean.a > 1e-6 { clean.b } else { 0.0 };
                let emit_a = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                *o = Rgba32F::new(base_r + er, base_g + eg, base_b + eb, out_a);
            }
        })
    }
}

/// Instantiates every plugin in the Sapphirus suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(OpticalGlowEffect),
        Box::new(StrayLightEffect),
        Box::new(ChromaticSplitEffect),
        Box::new(RadialBeamsEffect),
        Box::new(StarGlintEffect),
        Box::new(ProceduralFlareEffect),
        Box::new(ElectricArcEffect),
        Box::new(LensBokehEffect),
        Box::new(EdgeGlowEffect),
        Box::new(LightSweepEffect),
        Box::new(AtmosphereMistEffect),
        Box::new(PixelSortEffect),
        Box::new(AnamorphicStreakEffect),
        Box::new(SplitDiopterEffect),
        Box::new(SolarizeCurveEffect),
        Box::new(SpotlightBeamEffect),
        Box::new(NeonPathEffect),
        Box::new(HeatHazeEffect),
        Box::new(ChromeFinishEffect),
        Box::new(MultiGlowEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        SAPPHIRUS_OPTICAL_GLOW,
        c"br.com.bulldog.complements.sapphirus.optical_glow",
        1,
        0,
        || Box::new(OpticalGlowEffect)
    ),
    (
        SAPPHIRUS_STRAY_LIGHT,
        c"br.com.bulldog.complements.sapphirus.stray_light",
        1,
        0,
        || Box::new(StrayLightEffect)
    ),
    (
        SAPPHIRUS_CHROMATIC_SPLIT,
        c"br.com.bulldog.complements.sapphirus.chromatic_split",
        1,
        0,
        || Box::new(ChromaticSplitEffect)
    ),
    (
        SAPPHIRUS_RADIAL_BEAMS,
        c"br.com.bulldog.complements.sapphirus.radial_beams",
        1,
        0,
        || Box::new(RadialBeamsEffect)
    ),
    (
        SAPPHIRUS_STAR_GLINT,
        c"br.com.bulldog.complements.sapphirus.star_glint",
        1,
        0,
        || Box::new(StarGlintEffect)
    ),
    (
        SAPPHIRUS_PROCEDURAL_FLARE,
        c"br.com.bulldog.complements.sapphirus.procedural_flare",
        1,
        0,
        || Box::new(ProceduralFlareEffect)
    ),
    (
        SAPPHIRUS_ELECTRIC_ARC,
        c"br.com.bulldog.complements.sapphirus.electric_arc",
        1,
        0,
        || Box::new(ElectricArcEffect)
    ),
    (
        SAPPHIRUS_LENS_BOKEH,
        c"br.com.bulldog.complements.sapphirus.lens_bokeh",
        1,
        0,
        || Box::new(LensBokehEffect)
    ),
    (
        SAPPHIRUS_EDGE_GLOW,
        c"br.com.bulldog.complements.sapphirus.edge_glow",
        1,
        0,
        || Box::new(EdgeGlowEffect)
    ),
    (
        SAPPHIRUS_LIGHT_SWEEP,
        c"br.com.bulldog.complements.sapphirus.light_sweep",
        1,
        0,
        || Box::new(LightSweepEffect)
    ),
    (
        SAPPHIRUS_ATMOSPHERE_MIST,
        c"br.com.bulldog.complements.sapphirus.atmosphere_mist",
        1,
        0,
        || Box::new(AtmosphereMistEffect)
    ),
    (
        SAPPHIRUS_PIXEL_SORT,
        c"br.com.bulldog.complements.sapphirus.pixel_sort",
        1,
        0,
        || Box::new(PixelSortEffect)
    ),
    (
        SAPPHIRUS_ANAMORPHIC_STREAK,
        c"br.com.bulldog.complements.sapphirus.anamorphic_streak",
        1,
        0,
        || Box::new(AnamorphicStreakEffect)
    ),
    (
        SAPPHIRUS_SPLIT_DIOPTER,
        c"br.com.bulldog.complements.sapphirus.split_diopter",
        1,
        0,
        || Box::new(SplitDiopterEffect)
    ),
    (
        SAPPHIRUS_SOLARIZE_CURVE,
        c"br.com.bulldog.complements.sapphirus.solarize_curve",
        1,
        0,
        || Box::new(SolarizeCurveEffect)
    ),
    (
        SAPPHIRUS_SPOTLIGHT_BEAM,
        c"br.com.bulldog.complements.sapphirus.spotlight_beam",
        1,
        0,
        || Box::new(SpotlightBeamEffect)
    ),
    (
        SAPPHIRUS_NEON_PATH,
        c"br.com.bulldog.complements.sapphirus.neon_path",
        1,
        0,
        || Box::new(NeonPathEffect)
    ),
    (
        SAPPHIRUS_HEAT_HAZE,
        c"br.com.bulldog.complements.sapphirus.heat_haze",
        1,
        0,
        || Box::new(HeatHazeEffect)
    ),
    (
        SAPPHIRUS_CHROME_FINISH,
        c"br.com.bulldog.complements.sapphirus.chrome_finish",
        1,
        0,
        || Box::new(ChromeFinishEffect)
    ),
    (
        SAPPHIRUS_MULTI_GLOW,
        c"br.com.bulldog.complements.sapphirus.multi_glow",
        1,
        0,
        || Box::new(MultiGlowEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, Rgba32F};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn sapphirus_descriptors_and_glow_halo() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = OpticalGlowEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        src.set_pixel(12, 12, Rgba32F::WHITE);

        let mut out = pool.acquire(24, 24).unwrap();
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("threshold", ParamValue::Double(0.2));
        params.insert("intensity", ParamValue::Double(2.0));
        params.insert("radius", ParamValue::Double(0.15));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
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
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Dark neighbor next to bright pixel receives bloom halo
        assert!(out.get_pixel(13, 12).unwrap().r > 0.0);
        // Identity when intensity == 0
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn optical_glow_fades_smoothly_over_transparent_background() {
        let effect = OpticalGlowEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("threshold", ParamValue::Double(0.3));
        params.insert("intensity", ParamValue::Double(1.8));
        params.insert("radius", ParamValue::Double(0.12));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 22..=26u32 {
            for x in 22..=26u32 {
                src.set_pixel(x, y, Rgba32F::new(2.0, 1.8, 1.2, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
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
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let near = out.get_pixel(28, 24).unwrap();
        let mid = out.get_pixel(32, 24).unwrap();
        let far = out.get_pixel(36, 24).unwrap();
        assert!(
            near.a > mid.a && mid.a > far.a && far.a > 0.0,
            "bloom must decay smoothly over alpha: near={near:?} mid={mid:?} far={far:?}"
        );
        assert!(
            near.r * near.a > mid.r * mid.a && mid.r * mid.a > far.r * far.a,
            "premultiplied bloom radiance must decrease with distance"
        );
        assert_eq!(out.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);
    }

    fn render_stray(src: &LinearFrame, params: &ParamSet, frame_time: f64) -> LinearFrame {
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        let ctx = RenderContext {
            frame_time,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, src.width() as i32, src.height() as i32),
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
        StrayLightEffect
            .render(&inputs, &mut out, params, &ctx, &mut pool)
            .unwrap();
        out
    }

    #[test]
    fn stray_light_is_deterministic_and_drifts_over_time() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 16).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.15, 0.15, 0.15, 1.0));

        let params = ParamSet::defaults_from(&StrayLightEffect.descriptor().params);
        let f12_a = render_stray(&src, &params, 12.0);
        let f40 = render_stray(&src, &params, 40.0);
        let f12_b = render_stray(&src, &params, 12.0);

        assert_eq!(f12_a, f12_b);
        assert_ne!(f12_a, f40);
        // Warm emission brightens the red channel above the dark grey base.
        assert!(f12_a.pixels().iter().any(|p| p.r > 0.25));
    }

    #[test]
    fn stray_light_identity_blend_modes_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&StrayLightEffect.descriptor().params);
        assert_eq!(StrayLightEffect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(
            StrayLightEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        // HDR survives both Screen and Add without clipping or producing NaN/Inf.
        let mut screen_p = ParamSet::defaults_from(&StrayLightEffect.descriptor().params);
        screen_p.insert("intensity", ParamValue::Double(1.0));
        screen_p.insert("blend_mode", ParamValue::Choice(0));
        let mut add_p = screen_p.clone();
        add_p.insert("blend_mode", ParamValue::Choice(1));

        let field_s = StrayLightField::from_params(&screen_p, 5.0);
        let field_a = StrayLightField::from_params(&add_p, 5.0);
        let hdr_px = Rgba32F::new(3.0, 0.5, 0.2, 1.0);
        assert!(field_s.apply(hdr_px, 0.2, 0.2).r >= 3.0);
        assert!(field_a.apply(hdr_px, 0.2, 0.2).r >= 3.0);

        // Transparent source pixel does not leak hidden RGB channels.
        let hidden = field_a.apply(Rgba32F::new(0.0, 50.0, 0.0, 0.0), 0.5, 0.5);
        assert!(hidden.g < 10.0 && hidden.a <= 1.0);

        // Hostile non-finite pixels and times stay finite and non-negative.
        let hostile_field = StrayLightField::from_params(&add_p, f64::NAN);
        for px in [
            Rgba32F::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0),
            Rgba32F::new(f32::MAX, f32::MAX, -2.0, 1.0),
        ] {
            let out = hostile_field.apply(px, f32::NAN, f32::INFINITY);
            for c in [out.r, out.g, out.b, out.a] {
                assert!(c.is_finite() && c >= 0.0, "{out:?}");
            }
        }
    }

    #[test]
    fn chromatic_split_fringes_edges_while_keeping_center_aligned() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(25, 25).unwrap();
        // Horizontal white ramp in R=G=B: radial shift separates R and B away from center.
        for y in 0..25u32 {
            for x in 0..25u32 {
                let v = x as f32 / 24.0;
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let mut params = ParamSet::defaults_from(&ChromaticSplitEffect.descriptor().params);
        params.insert("strength", ParamValue::Double(0.08));
        let mut out = pool.acquire(1, 1).unwrap();
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 25, 25),
            rod: RectD::new(0.0, 0.0, 25.0, 25.0),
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
        ChromaticSplitEffect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Optical center has zero separation: R == G == B == 0.5.
        let center = out.get_pixel(12, 12).unwrap();
        assert!((center.r - center.g).abs() < 1e-5 && (center.b - center.g).abs() < 1e-5);

        // Near right edge (x = 22), Red samples closer to center (darker) and Blue outward (brighter).
        let edge = out.get_pixel(22, 12).unwrap();
        assert!(edge.b > edge.g && edge.g > edge.r, "{edge:?}");

        // Identity checks.
        params.insert("strength", ParamValue::Double(0.0));
        assert_eq!(
            ChromaticSplitEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );
    }

    #[test]
    fn radial_beams_casts_shafts_away_from_source_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = RadialBeamsEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("source", ParamValue::Point2D([0.15, 0.5]));
        active.insert("threshold", ParamValue::Double(0.3));
        active.insert("intensity", ParamValue::Double(2.0));
        active.insert("length", ParamValue::Double(0.75));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 14..=18u32 {
            for x in 11..=14u32 {
                src.set_pixel(x, y, Rgba32F::new(2.0, 2.0, 2.0, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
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
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Downwind of bright patch (away from origin) receives volumetric light shaft.
        let shaft = out.get_pixel(22, 16).unwrap();
        assert!(
            shaft.r > 0.2 && shaft.a > 0.1,
            "expected outward shaft: {shaft:?}"
        );
        // Opposite side of origin stays dark and transparent.
        assert_eq!(out.get_pixel(2, 16).unwrap(), Rgba32F::TRANSPARENT);
    }

    #[test]
    fn star_glint_casts_symmetric_dispersed_spikes_expands_rod_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = StarGlintEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let base_rod = RectD::new(0.0, 0.0, 100.0, 100.0);
        let expanded = effect.region_of_definition(base_rod, &params, 0.0);
        assert!(expanded.width() > base_rod.width());

        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        // 48x48 transparent frame with a bright specular star patch at center (24, 24).
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);
        for y in 23..=25u32 {
            for x in 23..=25u32 {
                src.set_pixel(x, y, Rgba32F::new(3.0, 3.0, 3.0, 1.0));
            }
        }

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("points", ParamValue::Choice(0)); // 4-Point axis-aligned cross at 0 deg
        active.insert("angle_deg", ParamValue::Double(0.0));
        active.insert("length", ParamValue::Double(0.4));
        active.insert("intensity", ParamValue::Double(2.0));
        active.insert("dispersion", ParamValue::Double(0.8));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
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
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Spikes illuminate horizontal & vertical arms symmetrically while off-axis corners stay dark.
        let right_arm = out.get_pixel(34, 24).unwrap();
        let left_arm = out.get_pixel(14, 24).unwrap();
        let top_arm = out.get_pixel(24, 34).unwrap();
        let diag_empty = out.get_pixel(36, 36).unwrap();
        assert!(
            right_arm.r > 0.1 && left_arm.r > 0.1 && top_arm.r > 0.1,
            "arms: R={right_arm:?} L={left_arm:?} T={top_arm:?}"
        );
        assert!(
            diag_empty.a < 0.01,
            "expected dark diagonal: {diag_empty:?}"
        );
        // Positive chromatic dispersion spreads red smoothly farther outward than blue along the spike.
        let near_arm = out.get_pixel(29, 24).unwrap();
        let far_arm = out.get_pixel(40, 24).unwrap();
        assert!(
            near_arm.r > right_arm.r && right_arm.r > far_arm.r,
            "expected smooth monotonic falloff: near={near_arm:?} mid={right_arm:?} far={far_arm:?}"
        );
        assert!(
            far_arm.r > far_arm.b,
            "expected spectral dispersion (R > B) at tip: {far_arm:?}"
        );
    }

    #[test]
    fn procedural_flare_renders_core_anamorphic_streak_axis_ghosts_and_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = ProceduralFlareEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("source", ParamValue::Point2D([0.25, 0.75]));
        active.insert("pivot", ParamValue::Point2D([0.5, 0.5]));
        active.insert("intensity", ParamValue::Double(1.2));
        active.insert("streak_strength", ParamValue::Double(1.0));
        active.insert("ghost_intensity", ParamValue::Double(1.2));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 64, 48),
            rod: RectD::new(0.0, 0.0, 64.0, 48.0),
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
        let mut out_with_ghosts = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_with_ghosts, &active, &ctx, &mut pool)
            .unwrap();

        let mut no_ghost_params = active.clone();
        no_ghost_params.insert("ghost_intensity", ParamValue::Double(0.0));
        let mut out_no_ghosts = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &inputs,
                &mut out_no_ghosts,
                &no_ghost_params,
                &ctx,
                &mut pool,
            )
            .unwrap();

        // Source core at (16, 36) is bright and peaks higher than off-axis corners.
        let core_px = out_with_ghosts.get_pixel(16, 36).unwrap();
        let off_axis_corner = out_with_ghosts.get_pixel(4, 4).unwrap();
        assert!(
            core_px.r > 1.0 && core_px.r > off_axis_corner.r * 5.0,
            "core={core_px:?} corner={off_axis_corner:?}"
        );

        // Opposite quadrant along optical axis (source (0.25, 0.75) -> pivot (0.5, 0.5) -> (0.75, 0.25))
        // receives polygonal aperture ghost energy when ghost_intensity > 0.
        let opposite_energy = |frame: &LinearFrame| -> f32 {
            let mut sum = 0.0_f32;
            for y in 4..24u32 {
                for x in 36..60u32 {
                    let p = frame.get_pixel(x, y).unwrap_or(Rgba32F::TRANSPARENT);
                    sum += p.r + p.g + p.b;
                }
            }
            sum
        };
        assert!(
            opposite_energy(&out_with_ghosts) > opposite_energy(&out_no_ghosts) + 1.0,
            "aperture ghosts should illuminate opposite optical-axis quadrant"
        );
    }

    #[test]
    fn electric_arc_connects_endpoints_is_deterministic_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = ElectricArcEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("start", ParamValue::Point2D([0.2, 0.5]));
        params.insert("end", ParamValue::Point2D([0.8, 0.5]));
        params.insert("jaggedness", ParamValue::Double(0.15));
        params.insert("intensity", ParamValue::Double(1.5));

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: bulldog_core::RectI::new(0, 0, 64, 48),
            rod: RectD::new(0.0, 0.0, 64.0, 48.0),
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
        let mut f10_a = pool.acquire(1, 1).unwrap();
        let mut f20 = pool.acquire(1, 1).unwrap();
        let mut f10_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f10_a, &params, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f20, &params, &mk_ctx(20.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10_b, &params, &mk_ctx(10.0), &mut pool)
            .unwrap();

        assert_eq!(f10_a, f10_b);
        assert_ne!(f10_a, f20);
        // Both endpoints (13, 24) and (51, 24) glow brightly while far top corner stays dark.
        assert!(f10_a.get_pixel(13, 24).unwrap().b > 0.5);
        assert!(f10_a.get_pixel(51, 24).unwrap().b > 0.5);
        assert_eq!(f10_a.get_pixel(1, 46).unwrap(), Rgba32F::TRANSPARENT);
    }
}
