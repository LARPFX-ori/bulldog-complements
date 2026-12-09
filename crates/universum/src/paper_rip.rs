//! **Bulldog Paper Rip** — Procedural torn-paper wipe transition with fibrous deckle edge.
//!
//! Tears away the outgoing clip along an organic multi-octave fBm contour with a textured
//! fibrous white paper edge, paper-grain bump shading, and soft drop shadow over the incoming clip.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Paper Rip transition.
pub const PAPER_RIP_ID: &str = "br.com.bulldog.complements.universum.paper_rip";

const RIP_DIRECTIONS: [&str; 4] = [
    "Left to Right",
    "Right to Left",
    "Center Split",
    "Diagonal Tear",
];

/// Procedural torn-paper wipe transition with fibrous deckle edge and cast shadow.
#[derive(Debug, Default)]
pub struct PaperRipTransition;

#[inline]
fn noise_1d(x: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let f = x - xi as f32;
    let s = f * f * (3.0 - 2.0 * f);
    let a = hash_2d_signed(xi, 0, seed, 19);
    let b = hash_2d_signed(xi + 1, 0, seed, 19);
    a + (b - a) * s
}

#[inline]
fn fbm_tear(coord: f32, roughness: f32, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.55_f32;
    let mut freq = 4.5_f32;
    for oct in 0..5u64 {
        sum += noise_1d(coord * freq, seed.wrapping_add(oct.wrapping_mul(0x517C))) * amp;
        freq *= 2.08;
        amp *= 0.52;
    }
    sum * roughness
}

#[inline]
fn smooth_step(e0: f32, e1: f32, x: f32) -> f32 {
    let span = e1 - e0;
    if span.abs() <= 1e-6 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - e0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl EffectPlugin for PaperRipTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PAPER_RIP_ID.to_owned(),
            label: "Bulldog Paper Rip".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Procedural torn-paper wipe transition featuring multi-octave jagged tear contours, fibrous white paper deckle margin, and soft drop shadow."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress (0.0 = SourceFrom, 1.0 = SourceTo)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "direction",
                    "Tear Direction",
                    "Geometry and sweep direction of the torn paper reveal",
                    0,
                    &RIP_DIRECTIONS,
                ),
                ParamDescriptor::double(
                    "edge_width",
                    "Torn Margin Width",
                    "Width of the exposed white fibrous paper edge normalized to frame size",
                    0.042,
                    0.005,
                    0.15,
                ),
                ParamDescriptor::double(
                    "roughness",
                    "Tear Jaggedness",
                    "Amplitude of organic paper tear irregularities",
                    0.14,
                    0.01,
                    0.35,
                ),
                ParamDescriptor::double(
                    "shadow_strength",
                    "Drop Shadow",
                    "Depth of the soft cast shadow thrown by the torn paper onto the incoming clip",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "paper_color",
                    "Paper Fiber Color",
                    "Linear tint of the torn paper deckle margin",
                    [0.92, 0.89, 0.82, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic tear contour seed",
                    73,
                    0,
                    10_000,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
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
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        let width = from_img.width().max(to_img.width());
        let height = from_img.height().max(to_img.height());
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        if progress <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = from_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }
        if progress >= 1.0 - 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = to_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }

        let dir = params.get_choice("direction", 0, RIP_DIRECTIONS.len());
        let edge_w = params.get_double("edge_width", 0.042, 0.005, 0.15) as f32;
        let roughness = params.get_double("roughness", 0.14, 0.01, 0.35) as f32;
        let shadow_strength = params.get_double("shadow_strength", 0.55, 0.0, 1.0) as f32;
        let [pr, pg, pb, _] = params.get_rgba("paper_color", [0.92, 0.89, 0.82, 1.0]);
        let seed = params.get_int("seed", 73, 0, 10_000) as u64;

        let margin = roughness + edge_w + 0.06;
        let sweep = -margin + progress * (1.0 + 2.0 * margin);
        let shadow_w = (edge_w * 0.95).max(0.015);
        let aa = (inv_w.min(inv_h) * 0.85).min(edge_w * 0.3);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                // Evaluate signed distance `d` from the advancing tear boundary:
                // d < 0 => revealed To clip; 0 <= d < edge_w => torn paper deckle; d >= edge_w => From clip.
                let (axis, perp, split_side) = match dir {
                    1 => (1.0 - u, v, 0u64),
                    2 => {
                        let dist_c = (u - 0.5).abs() * 2.0;
                        let side = if u < 0.5 { 0u64 } else { 1u64 };
                        (dist_c, v, side)
                    }
                    3 => ((u + v) * 0.5, (u - v) * 0.707 + 0.5, 0u64),
                    _ => (u, v, 0u64),
                };

                let tear_seed = seed.wrapping_add(split_side.wrapping_mul(0x9E37_79B9));
                let outer_jag = fbm_tear(perp, roughness, tear_seed);
                let inner_jag = fbm_tear(perp * 1.65 + 3.1, roughness * 0.45, tear_seed ^ 0xBF58);

                let d_outer = axis - (sweep + outer_jag);
                let d_inner = d_outer - (edge_w + inner_jag * 0.35).max(0.004);

                let from_px = from_img.sample_bilinear(u, v, true).sanitized();
                let to_px = to_img.sample_bilinear(u, v, true).sanitized();

                if d_inner > aa {
                    // Unripped outgoing clip.
                    *o = from_px;
                } else if d_outer < -shadow_w {
                    // Cleanly revealed incoming clip.
                    *o = to_px;
                } else {
                    // Composite shadow onto incoming clip.
                    let sh_mask = if d_outer < 0.0 {
                        let t = safe_clamp_f32(1.0 + d_outer / shadow_w, 0.0, 1.0);
                        t * t * shadow_strength * 0.72
                    } else {
                        0.0
                    };
                    let bg = Rgba32F::new(
                        to_px.r * (1.0 - sh_mask),
                        to_px.g * (1.0 - sh_mask),
                        to_px.b * (1.0 - sh_mask),
                        to_px.a,
                    );

                    // Paper fiber texture inside the torn deckle margin.
                    let fiber = hash_2d_signed(x as i32, y as i32, seed, 53) * 0.08
                        + noise_1d(perp * 48.0 + axis * 12.0, seed ^ 0xA5A5) * 0.07;
                    let paper_col = Rgba32F::new(
                        (pr.max(0.0) * (1.0 + fiber)).max(0.0),
                        (pg.max(0.0) * (1.0 + fiber)).max(0.0),
                        (pb.max(0.0) * (1.0 + fiber)).max(0.0),
                        1.0,
                    );

                    let paper_cov = smooth_step(-aa, aa, d_outer);
                    let from_cov = smooth_step(-aa, aa, d_inner);
                    let with_paper = bg.lerp(paper_col, paper_cov);
                    *o = with_paper.lerp(from_px, from_cov);
                }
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
    fn paper_rip_reveals_incoming_with_bright_torn_edge_and_respects_endpoints() {
        let effect = PaperRipTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(48, 24).unwrap();
        let mut to = pool.acquire(48, 24).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.8, 0.05, 0.05, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.05, 0.1, 0.8, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 24),
            rod: RectD::new(0.0, 0.0, 48.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        p.insert("Transition", ParamValue::Double(0.5));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // Left revealed = blue To, right unripped = red From, and bright deckle paper margin appears in between.
        assert!(out.get_pixel(2, 12).unwrap().b > 0.7);
        assert!(out.get_pixel(45, 12).unwrap().r > 0.7);
        let has_paper = (0..48u32).any(|x| {
            let px = out.get_pixel(x, 12).unwrap();
            px.r > 0.7 && px.g > 0.7 && px.b > 0.65
        });
        assert!(
            has_paper,
            "expected bright fibrous paper deckle edge along tear"
        );
    }
}
