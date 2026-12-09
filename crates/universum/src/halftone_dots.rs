//! **Bulldog Halftone Dots** — Resolution-independent halftone screen & RGB LED matrix.
//!
//! Transforms footage into rotated print halftone circles, concentric line rings, or
//! illuminated RGB LED display dots with configurable cell pitch, dot softness, and ink mode.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Halftone Dots stylization effect.
pub const HALFTONE_DOTS_ID: &str = "br.com.bulldog.complements.universum.halftone_dots";

const PATTERNS: [&str; 3] = ["Print Dots", "Concentric Rings", "RGB LED Matrix"];
const COLOR_MODES: [&str; 2] = ["Full Color", "Monochrome Ink"];

/// Geometric halftone dot screen and RGB LED matrix stylizer.
#[derive(Debug, Default)]
pub struct HalftoneDotsEffect;

#[inline]
fn smooth_step(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - edge0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl EffectPlugin for HalftoneDotsEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: HALFTONE_DOTS_ID.to_owned(),
            label: "Bulldog Halftone Dots".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Resolution-independent geometric halftone dot screen, concentric rings, and RGB LED matrix stylization."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "pattern",
                    "Pattern Style",
                    "Halftone screen geometry (Print Dots, Concentric Rings, or RGB LED Matrix)",
                    0,
                    &PATTERNS,
                ),
                ParamDescriptor::double(
                    "cell_size",
                    "Cell Size",
                    "Dot grid pitch normalized to frame height",
                    0.018,
                    0.004,
                    0.10,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Screen Angle",
                    "Rotation angle of the halftone lattice in degrees",
                    22.5,
                    -90.0,
                    90.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Dot Softness",
                    "Anti-aliasing edge feather of each halftone dot",
                    0.12,
                    0.01,
                    0.5,
                ),
                ParamDescriptor::choice(
                    "color_mode",
                    "Color Mode",
                    "Preserve full source color or print single-ink dots over paper color",
                    0,
                    &COLOR_MODES,
                ),
                ParamDescriptor::rgba(
                    "paper_color",
                    "Background / Paper",
                    "Linear background color between halftone dots",
                    [0.03, 0.03, 0.04, 1.0],
                ),
                ParamDescriptor::rgba(
                    "ink_color",
                    "Monochrome Ink",
                    "Dot ink color used in Monochrome Ink mode",
                    [0.95, 0.90, 0.78, 1.0],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and halftone output (1.0)",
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
        let pattern = params.get_choice("pattern", 0, PATTERNS.len());
        let cell_size = params.get_double("cell_size", 0.018, 0.004, 0.10) as f32;
        let angle_rad = (params.get_double("angle_deg", 22.5, -90.0, 90.0) as f32).to_radians();
        let softness = params.get_double("softness", 0.12, 0.01, 0.5) as f32;
        let mono_mode = params.get_choice("color_mode", 0, COLOR_MODES.len()) == 1;
        let [pr, pg, pb, _] = params.get_rgba("paper_color", [0.03, 0.03, 0.04, 1.0]);
        let [ir, ig, ib, _] = params.get_rgba("ink_color", [0.95, 0.90, 0.78, 1.0]);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_cell = safe_div_f32(1.0, cell_size.max(0.002), 50.0);
        let (sin_a, cos_a) = angle_rad.sin_cos();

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

                // Isotropic coordinates centered at (0.5, 0.5) in frame-height units.
                let dx = (u - 0.5) * aspect;
                let dy = v - 0.5;

                // Rotate into halftone screen lattice (LED Matrix stays axis-aligned unless rotated).
                let rx = (dx * cos_a - dy * sin_a) * inv_cell;
                let ry = (dx * sin_a + dy * cos_a) * inv_cell;

                let cell_x = rx.floor() + 0.5;
                let cell_y = ry.floor() + 0.5;
                let lx = rx - cell_x; // -0.5..=0.5
                let ly = ry - cell_y; // -0.5..=0.5

                // Sample source color at cell center for crisp dot tone.
                let cx_iso = (cell_x * cos_a + cell_y * sin_a) * cell_size;
                let cy_iso = (-cell_x * sin_a + cell_y * cos_a) * cell_size;
                let su = safe_clamp_f32(0.5 + safe_div_f32(cx_iso, aspect, 0.0), 0.0, 1.0);
                let sv = safe_clamp_f32(0.5 + cy_iso, 0.0, 1.0);
                let cell_px = src.sample_bilinear(su, sv, true).sanitized();
                let luma = safe_clamp_f32(cell_px.luma_rec709().max(0.0).sqrt(), 0.0, 1.2);

                let styled = match pattern {
                    2 => {
                        // RGB LED Matrix: 3 vertical sub-diodes inside each circular/pill housing.
                        let dist_y = ly.abs();
                        let sub_x_r = (lx + 0.28) * 2.6;
                        let sub_x_g = lx * 2.6;
                        let sub_x_b = (lx - 0.28) * 2.6;

                        let d_r = sub_x_r.hypot(dist_y * 1.35);
                        let d_g = sub_x_g.hypot(dist_y * 1.35);
                        let d_b = sub_x_b.hypot(dist_y * 1.35);

                        let rad_r =
                            0.22 + 0.36 * safe_clamp_f32(cell_px.r.max(0.0).sqrt(), 0.0, 1.0);
                        let rad_g =
                            0.22 + 0.36 * safe_clamp_f32(cell_px.g.max(0.0).sqrt(), 0.0, 1.0);
                        let rad_b =
                            0.22 + 0.36 * safe_clamp_f32(cell_px.b.max(0.0).sqrt(), 0.0, 1.0);

                        let mr = 1.0 - smooth_step(rad_r - softness, rad_r + softness, d_r);
                        let mg = 1.0 - smooth_step(rad_g - softness, rad_g + softness, d_g);
                        let mb = 1.0 - smooth_step(rad_b - softness, rad_b + softness, d_b);

                        let r = pr + (cell_px.r.max(0.0) * 1.65 - pr) * mr;
                        let g = pg + (cell_px.g.max(0.0) * 1.65 - pg) * mg;
                        let b = pb + (cell_px.b.max(0.0) * 1.65 - pb) * mb;
                        Rgba32F::new(r.max(0.0), g.max(0.0), b.max(0.0), clean.a)
                    }
                    1 => {
                        // Concentric Rings modulated by cell luminance.
                        let dist = lx.hypot(ly);
                        let ring_r = 0.42 * safe_clamp_f32(luma, 0.05, 1.0);
                        let half_thick = 0.06 + 0.14 * safe_clamp_f32(luma, 0.0, 1.0);
                        let edge = (dist - ring_r).abs();
                        let mask = 1.0
                            - smooth_step(
                                half_thick - softness * 0.5,
                                half_thick + softness * 0.5,
                                edge,
                            );
                        let (dr, dg, db) = if mono_mode {
                            (ir, ig, ib)
                        } else {
                            (cell_px.r.max(0.0), cell_px.g.max(0.0), cell_px.b.max(0.0))
                        };
                        Rgba32F::new(
                            pr + (dr - pr) * mask,
                            pg + (dg - pg) * mask,
                            pb + (db - pb) * mask,
                            clean.a,
                        )
                    }
                    _ => {
                        // Classic Print Dots: dot area proportional to perceptual luminance.
                        let dist = lx.hypot(ly);
                        let dot_r = 0.52 * safe_clamp_f32(luma, 0.0, 1.0);
                        let mask =
                            1.0 - smooth_step(dot_r - softness * 0.5, dot_r + softness * 0.5, dist);
                        let (dr, dg, db) = if mono_mode {
                            (ir, ig, ib)
                        } else {
                            let inv_l = safe_div_f32(1.0, cell_px.luma_rec709().max(0.08), 1.0);
                            let boost = safe_clamp_f32(inv_l.sqrt(), 1.0, 1.8);
                            (
                                cell_px.r.max(0.0) * boost,
                                cell_px.g.max(0.0) * boost,
                                cell_px.b.max(0.0) * boost,
                            )
                        };
                        Rgba32F::new(
                            pr + (dr - pr) * mask,
                            pg + (dg - pg) * mask,
                            pb + (db - pb) * mask,
                            clean.a,
                        )
                    }
                };

                *o = if mix >= 1.0 - 1e-6 {
                    styled
                } else {
                    clean.lerp(styled, mix)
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

    #[test]
    fn halftone_dots_modulates_brightness_across_patterns_and_respects_identity() {
        let effect = HalftoneDotsEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        for y in 0..48u32 {
            for x in 0..48u32 {
                let v = if x < 24 { 0.05 } else { 0.9 };
                src.set_pixel(x, y, Rgba32F::new(v, v * 0.8, v * 0.6, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        for pattern in [0, 1, 2] {
            let mut active = ParamSet::defaults_from(&effect.descriptor().params);
            active.insert("pattern", ParamValue::Choice(pattern));
            active.insert("cell_size", ParamValue::Double(0.10));
            effect
                .render(&inputs, &mut out, &active, &ctx, &mut pool)
                .unwrap();

            let dark_sum: f32 = (4..44u32)
                .map(|y| out.get_pixel(10, y).unwrap().luma_rec709())
                .sum();
            let bright_sum: f32 = (4..44u32)
                .map(|y| out.get_pixel(36, y).unwrap().luma_rec709())
                .sum();
            assert!(
                bright_sum > dark_sum * 2.0,
                "pattern {pattern}: bright={bright_sum} dark={dark_sum}"
            );
        }
    }
}
