//! **Bulldog Neon Path** — Procedural glowing parametric neon curves and light trails.
//!
//! Renders deterministic, resolution-independent parametric neon paths (Orbit Loop,
//! Figure-Eight, Lissajous Knot, and Wave Ring) with tapered luminous tails, bright
//! incandescent cores, and soft exponential HDR halos in linear light.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Sapphirus Neon Path filter.
pub const NEON_PATH_ID: &str = "br.com.bulldog.complements.sapphirus.neon_path";

/// Fixed upper bound on parametric polyline segments per curve (§0.5, stack-allocated).
const MAX_SEGMENTS: usize = 64;

/// Procedural glowing parametric neon path and animated light trail generator.
#[derive(Debug, Default)]
pub struct NeonPathEffect;

#[derive(Clone, Copy, Default)]
struct NeonSeg {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    taper: f32,
}

#[inline]
fn eval_curve(shape: usize, phase: f32, radius: f32) -> (f32, f32) {
    let a = phase * TAU;
    match shape {
        // Orbit Loop: clean tilted elliptical orbit.
        0 => (a.cos() * radius * 1.22, a.sin() * radius * 0.78),
        // Figure-Eight (lemniscate-like infinity loop).
        1 => (a.sin() * radius * 1.25, (2.0 * a).sin() * radius * 0.62),
        // Lissajous Knot (3:2 harmonic weave).
        2 => (
            (3.0 * a).sin() * radius * 1.15,
            (2.0 * a + 0.55).sin() * radius * 0.85,
        ),
        // Wave Ring: modulated harmonic neon halo ring.
        _ => {
            let r = radius * (0.86 + 0.18 * (5.0 * a).sin());
            (a.cos() * r, a.sin() * r)
        }
    }
}

#[inline]
fn point_to_segment_dist(px: f32, py: f32, seg: &NeonSeg) -> f32 {
    let abx = seg.bx - seg.ax;
    let aby = seg.by - seg.ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-10 {
        safe_clamp_f32(((px - seg.ax) * abx + (py - seg.ay) * aby) / len2, 0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (seg.ax + abx * t);
    let dy = py - (seg.ay + aby * t);
    dx.hypot(dy)
}

#[inline]
fn screen_channel(base: f32, add: f32) -> f32 {
    let b = base.max(0.0);
    let a = add.max(0.0);
    let base_sdr = b.min(1.0);
    let add_sdr = a.min(1.0);
    let screened = 1.0 - (1.0 - base_sdr) * (1.0 - add_sdr);
    screened + (b - base_sdr) + (a - add_sdr) * 0.5
}

impl EffectPlugin for NeonPathEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: NEON_PATH_ID.to_owned(),
            label: "Bulldog Neon Path".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Procedural glowing parametric neon paths and animated comet trails (Orbit Loop, Figure-Eight, Lissajous Knot, Wave Ring) in linear HDR light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "shape",
                    "Path Shape",
                    "Parametric neon curve geometry",
                    0,
                    &["Orbit Loop", "Figure-Eight", "Lissajous Knot", "Wave Ring"],
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized center of the neon path",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "size",
                    "Path Size",
                    "Curve radius normalized to the shorter frame dimension",
                    0.32,
                    0.04,
                    0.9,
                ),
                ParamDescriptor::double(
                    "thickness",
                    "Core Thickness",
                    "Inner neon tube width normalized to frame height",
                    0.008,
                    0.001,
                    0.08,
                ),
                ParamDescriptor::double(
                    "glow_spread",
                    "Glow Spread",
                    "Soft exponential outer halo radius normalized to frame height",
                    0.045,
                    0.002,
                    0.25,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Emission Intensity",
                    "Linear HDR emission gain (0.0 disables effect)",
                    1.5,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::double(
                    "arc_length",
                    "Trail Length",
                    "Fraction of the closed curve illuminated (1.0 = full closed loop)",
                    0.68,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::double(
                    "travel_speed",
                    "Travel Speed",
                    "Revolutions per second along the parametric path",
                    0.6,
                    -4.0,
                    4.0,
                ),
                ParamDescriptor::rgba(
                    "core_color",
                    "Core Color",
                    "Incandescent inner neon filament color",
                    [0.92, 0.98, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "glow_color",
                    "Halo Color",
                    "Outer neon atmospheric glow color",
                    [0.1, 0.58, 1.0, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Compositing mode over the source frame",
                    0,
                    &["Add", "Screen", "Over Source"],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.5, 0.0, 5.0);
        if intensity <= 1e-6 {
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

        let intensity = params.get_double("intensity", 1.5, 0.0, 5.0) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let shape = params.get_choice("shape", 0, 4);
        let center = params.get_point2d("center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let size = params.get_double("size", 0.32, 0.04, 0.9) as f32;
        let thickness = params.get_double("thickness", 0.008, 0.001, 0.08) as f32;
        let glow_spread = params.get_double("glow_spread", 0.045, 0.002, 0.25) as f32;
        let arc_length = params.get_double("arc_length", 0.68, 0.05, 1.0) as f32;
        let travel_speed = params.get_double("travel_speed", 0.6, -4.0, 4.0) as f32;
        let core_color = params.get_rgba("core_color", [0.92, 0.98, 1.0, 1.0]);
        let glow_color = params.get_rgba("glow_color", [0.1, 0.58, 1.0, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 3);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_ref = safe_div_f32(1.0, ref_dim, 0.0);
        let cx_norm = center[0] * wf * inv_ref;
        let cy_norm = center[1] * hf * inv_ref;

        let t_sec = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let head_phase = t_sec * travel_speed;
        let full_loop = arc_length >= 0.995;

        // Precompute bounded polyline segments and tight bounding box on the stack.
        let mut segs = [NeonSeg::default(); MAX_SEGMENTS];
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let step = arc_length / (MAX_SEGMENTS as f32);
        for (i, slot) in segs.iter_mut().enumerate() {
            let f0 = (i as f32) / (MAX_SEGMENTS as f32);
            let f1 = ((i + 1) as f32) / (MAX_SEGMENTS as f32);
            let p0 = head_phase - arc_length + (i as f32) * step;
            let p1 = p0 + step;
            let (ax, ay) = eval_curve(shape, p0, size);
            let (bx, by) = eval_curve(shape, p1, size);
            let sax = cx_norm + ax;
            let say = cy_norm + ay;
            let sbx = cx_norm + bx;
            let sby = cy_norm + by;
            let mid_frac = 0.5 * (f0 + f1);
            let taper = if full_loop {
                1.0
            } else {
                0.15 + 0.85 * mid_frac * mid_frac
            };
            *slot = NeonSeg {
                ax: sax,
                ay: say,
                bx: sbx,
                by: sby,
                taper,
            };
            min_x = min_x.min(sax).min(sbx);
            max_x = max_x.max(sax).max(sbx);
            min_y = min_y.min(say).min(sby);
            max_y = max_y.max(say).max(sby);
        }

        let pad = glow_spread * 5.0 + thickness * 2.0;
        min_x -= pad;
        max_x += pad;
        min_y -= pad;
        max_y += pad;

        // Keep thin tubes visible even on small test frames.
        let eff_thick = thickness.max(inv_ref * 0.9);
        let eff_glow = glow_spread.max(eff_thick * 1.6);
        let inv_thick = safe_div_f32(1.0, eff_thick, 100.0);
        let inv_glow = safe_div_f32(1.0, eff_glow, 20.0);

        let cr = core_color[0].max(0.0);
        let cg = core_color[1].max(0.0);
        let cb = core_color[2].max(0.0);
        let gr = glow_color[0].max(0.0);
        let gg = glow_color[1].max(0.0);
        let gb = glow_color[2].max(0.0);

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_ref;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            if py < min_y || py > max_y {
                for (sp, dst) in src_row.iter().zip(out_row.iter_mut()) {
                    let base = sp.sanitized();
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                }
                return;
            }

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_ref;
                let base = sp.sanitized();

                if px < min_x || px > max_x {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                let mut best_core = 0.0_f32;
                let mut best_halo = 0.0_f32;
                for seg in &segs {
                    let d = point_to_segment_dist(px, py, seg);
                    let w_core = (-(d * inv_thick) * (d * inv_thick)).exp() * seg.taper;
                    let w_halo = (-d * inv_glow).exp() * seg.taper;
                    if w_core > best_core {
                        best_core = w_core;
                    }
                    if w_halo > best_halo {
                        best_halo = w_halo;
                    }
                }

                let core_e = best_core * intensity;
                let halo_e = best_halo * best_halo * intensity * 0.85;
                let er = cr * core_e + gr * halo_e;
                let eg = cg * core_e + gg * halo_e;
                let eb = cb * core_e + gb * halo_e;

                if er + eg + eb <= 1e-6 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                let emit_a = safe_clamp_f32(
                    best_core.max(best_halo * 0.75) * intensity.min(1.0),
                    0.0,
                    1.0,
                );
                let (out_r, out_g, out_b, out_a) = match blend_mode {
                    1 => (
                        screen_channel(base.r, er),
                        screen_channel(base.g, eg),
                        screen_channel(base.b, eb),
                        safe_clamp_f32(base.a.max(emit_a), 0.0, 1.0),
                    ),
                    2 => {
                        let inv_ea = 1.0 - emit_a;
                        (
                            base.r.max(0.0) * inv_ea + er,
                            base.g.max(0.0) * inv_ea + eg,
                            base.b.max(0.0) * inv_ea + eb,
                            safe_clamp_f32(emit_a + base.a * inv_ea, 0.0, 1.0),
                        )
                    }
                    _ => (
                        base.r.max(0.0) + er,
                        base.g.max(0.0) + eg,
                        base.b.max(0.0) + eb,
                        safe_clamp_f32(base.a.max(emit_a), 0.0, 1.0),
                    ),
                };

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

    fn mk_ctx(w: u32, h: u32, t: f64) -> RenderContext<'static> {
        RenderContext {
            frame_time: t,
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
    fn neon_path_emits_glowing_orbit_deterministically_and_respects_identity() {
        let effect = NeonPathEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let (w, h) = (80u32, 60u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.02, 0.02, 0.03, 1.0));
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("shape", ParamValue::Choice(0));
        active.insert("arc_length", ParamValue::Double(0.65));
        active.insert("intensity", ParamValue::Double(2.0));

        let mut f0_a = pool.acquire(1, 1).unwrap();
        let mut f0_b = pool.acquire(1, 1).unwrap();
        let mut f12 = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f0_a, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f0_b, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f12, &active, &mk_ctx(w, h, 12.0), &mut pool)
            .unwrap();

        assert_eq!(f0_a, f0_b, "neon path must be deterministic per frame_time");
        assert_ne!(f0_a, f12, "traveling neon tail must advance over time");

        let peak = f0_a
            .pixels()
            .iter()
            .map(|p| p.r.max(p.g).max(p.b))
            .fold(0.0_f32, f32::max);
        let corner = f0_a.get_pixel(1, 1).unwrap();
        assert!(
            peak > 1.2 && peak > corner.b * 8.0,
            "neon path peak should strongly exceed dark corner: peak={peak} corner={corner:?}"
        );
    }
}
