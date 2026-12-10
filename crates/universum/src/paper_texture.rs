//! **Bulldog Paper Texture** — Procedural stop-motion paper grain, folds, and cardstock overlay.
//!
//! Synthesizes tactile organic paper fiber grain, crumpled fold creases, and warm archival
//! cardstock tone with posterized stop-motion frame stepping and Multiply/Overlay/Soft Light modes.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Paper Texture tactile overlay effect.
pub const PAPER_TEXTURE_ID: &str = "br.com.bulldog.complements.universum.paper_texture";

const BLEND_MODES: [&str; 3] = ["Multiply", "Overlay", "Soft Light"];

/// Procedural tactile paper fiber and crumpled-fold overlay with stop-motion frame hold.
#[derive(Debug, Default)]
pub struct PaperTextureEffect;

#[inline]
fn value_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - xi as f32;
    let fy = y - yi as f32;
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);

    let n00 = hash_2d_signed(xi, yi, seed, 37) * 0.5 + 0.5;
    let n10 = hash_2d_signed(xi + 1, yi, seed, 37) * 0.5 + 0.5;
    let n01 = hash_2d_signed(xi, yi + 1, seed, 37) * 0.5 + 0.5;
    let n11 = hash_2d_signed(xi + 1, yi + 1, seed, 37) * 0.5 + 0.5;

    let nx0 = n00 + (n10 - n00) * sx;
    let nx1 = n01 + (n11 - n01) * sx;
    nx0 + (nx1 - nx0) * sy
}

/// Ridged crease noise producing crisp paper fold lines.
#[inline]
fn crease_fbm(mut x: f32, mut y: f32, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.55_f32;
    let mut norm = 0.0_f32;
    for oct in 0..4u64 {
        let n = value_noise_2d(x, y, seed.wrapping_add(oct.wrapping_mul(0x9E37)));
        let ridge = 1.0 - (n * 2.0 - 1.0).abs();
        sum += ridge * ridge * amp;
        norm += amp;
        let nx = x * 1.72 - y * 1.08 + 3.1;
        let ny = x * 1.08 + y * 1.72 - 2.4;
        x = nx;
        y = ny;
        amp *= 0.48;
    }
    safe_div_f32(sum, norm, 0.5)
}

#[inline]
fn blend_paper_channel(base: f32, tex: f32, mode: usize) -> f32 {
    let b = base.max(0.0);
    let t = safe_clamp_f32(tex, 0.0, 2.0);
    match mode {
        1 => {
            // Overlay
            let bc = b.min(1.0);
            let res = if bc < 0.5 {
                2.0 * bc * t
            } else {
                1.0 - 2.0 * (1.0 - bc) * (1.0 - t.min(1.0))
            };
            res + (b - bc)
        }
        2 => {
            // Soft Light
            let bc = b.min(1.0);
            let tc = t.min(1.0);
            let res = (1.0 - 2.0 * tc) * bc * bc + 2.0 * tc * bc;
            res + (b - bc)
        }
        _ => b * t, // Multiply
    }
}

impl EffectPlugin for PaperTextureEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PAPER_TEXTURE_ID.to_owned(),
            label: "Bulldog Paper Texture".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Procedural stop-motion paper grain, crumpled fold creases, and warm cardstock surface overlay with Multiply, Overlay, and Soft Light blending."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "grain_depth",
                    "Fiber Grain",
                    "Tactile micro-fiber surface roughness of the paper sheet",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "creases",
                    "Crumple Creases",
                    "Visibility of folded and crumpled ridge highlights/shadows",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Texture Scale",
                    "Spatial density of folds and paper fibers",
                    5.5,
                    1.0,
                    20.0,
                ),
                ParamDescriptor::int(
                    "step_frames",
                    "Stop-Motion Hold",
                    "Hold each paper texture frame for N timeline frames (0 = static sheet)",
                    3,
                    0,
                    24,
                ),
                ParamDescriptor::rgba(
                    "paper_tint",
                    "Paper Tint",
                    "Linear cardstock color tint (warm cream default)",
                    [0.96, 0.91, 0.82, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Optical blend mode combining the paper sheet with footage",
                    0,
                    &BLEND_MODES,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic paper sheet seed",
                    59,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master blend strength of the paper overlay (0.0 = bypass)",
                    0.65,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0);
        if opacity <= 1e-6 {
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
        let grain_depth = params.get_double("grain_depth", 0.55, 0.0, 1.0) as f32;
        let creases = params.get_double("creases", 0.45, 0.0, 1.0) as f32;
        let scale = params.get_double("scale", 5.5, 1.0, 20.0) as f32;
        let step_frames = params.get_int("step_frames", 3, 0, 24);
        let [tr, tg, tb, _] = params.get_rgba("paper_tint", [0.96, 0.91, 0.82, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, BLEND_MODES.len());
        let seed = params.get_int("seed", 59, 0, 10_000) as u64;
        let opacity = params.get_double("opacity", 0.65, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let t_clean = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6);
        let sheet_bucket = if step_frames <= 0 {
            0u64
        } else {
            (t_clean / f64::from(step_frames)).floor() as i64 as u64
        };
        let sheet_seed = seed ^ sheet_bucket.wrapping_mul(0x9E37_79B9_7F4A_7C15);

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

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
                let px = u * aspect * scale;
                let py = v * scale;

                // Fine cellulose fiber + directional weave + crumpled fold ridges.
                let fine = value_noise_2d(px * 18.0, py * 18.0, sheet_seed ^ 0x517C) - 0.5;
                let fibers = value_noise_2d(px * 42.0, py * 9.0, sheet_seed ^ 0xD1B5) - 0.5;
                let fold = crease_fbm(px, py, sheet_seed) - 0.55;

                // Neutral base around 0.88 (Multiply) or 0.5 (Overlay/Soft Light).
                let neutral = if blend_mode == 0 { 0.88 } else { 0.5 };
                let tex_luma = safe_clamp_f32(
                    neutral + (fine * 0.28 + fibers * 0.20) * grain_depth + fold * 0.42 * creases,
                    0.08,
                    1.15,
                );

                let pr = blend_paper_channel(clean.r, tex_luma * tr.max(0.0), blend_mode);
                let pg = blend_paper_channel(clean.g, tex_luma * tg.max(0.0), blend_mode);
                let pb = blend_paper_channel(clean.b, tex_luma * tb.max(0.0), blend_mode);

                let textured = Rgba32F::new(pr.max(0.0), pg.max(0.0), pb.max(0.0), clean.a);
                *o = if opacity >= 1.0 - 1e-6 {
                    textured
                } else {
                    clean.lerp(textured, opacity)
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
    fn paper_texture_holds_stop_motion_steps_and_respects_identity() {
        let effect = PaperTextureEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.5, 0.5, 0.5, 1.0));

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);

        let mut f0 = pool.acquire(1, 1).unwrap();
        let mut f1 = pool.acquire(1, 1).unwrap();
        let mut f3 = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f0, &active, &mk_ctx(0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f1, &active, &mk_ctx(1.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f3, &active, &mk_ctx(3.0), &mut pool)
            .unwrap();

        // With default step_frames=3, frames 0 and 1 share the exact same paper sheet; frame 3 advances.
        assert_eq!(f0, f1);
        assert_ne!(f0, f3);
        assert_ne!(f0, src);
    }
}
