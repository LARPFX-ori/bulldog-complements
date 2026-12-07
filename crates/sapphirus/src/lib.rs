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

use core::f32::consts::TAU;

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F, hash_u64,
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
                    let luma = s.luma_rec709();
                    let excess = (luma - threshold).max(0.0);
                    let weight = if luma > 1e-5 { excess / luma } else { 0.0 };
                    *h_px = Rgba32F::new(
                        s.r * weight * s.a,
                        s.g * weight * s.a,
                        s.b * weight * s.a,
                        s.a,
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
                    let gr = (b.r * tr * intensity).max(0.0);
                    let gg = (b.g * tg * intensity).max(0.0);
                    let gb = (b.b * tb * intensity).max(0.0);
                    let (r, g, b_ch) = if blend_mode == 1 {
                        // Screen blend
                        (
                            1.0 - (1.0 - safe_clamp_f32(s.r, 0.0, 1.0))
                                * (1.0 - safe_clamp_f32(gr, 0.0, 1.0)),
                            1.0 - (1.0 - safe_clamp_f32(s.g, 0.0, 1.0))
                                * (1.0 - safe_clamp_f32(gg, 0.0, 1.0)),
                            1.0 - (1.0 - safe_clamp_f32(s.b, 0.0, 1.0))
                                * (1.0 - safe_clamp_f32(gb, 0.0, 1.0)),
                        )
                    } else {
                        // Physical additive HDR blend
                        (s.r + gr, s.g + gg, s.b + gb)
                    };
                    let glow_luma = (0.2126 * gr + 0.7152 * gg + 0.0722 * gb).min(1.0);
                    let out_a = safe_clamp_f32(s.a + glow_luma * (1.0 - s.a), 0.0, 1.0);
                    *o = Rgba32F::new(r, g, b_ch, out_a);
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

/// Returns static descriptors for every plugin in the Sapphirus suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Sapphirus suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![Box::new(OpticalGlowEffect), Box::new(StrayLightEffect)]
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
}
