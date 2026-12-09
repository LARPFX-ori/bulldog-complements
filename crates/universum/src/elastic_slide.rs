//! **Bulldog Elastic Slide** — Directional push/slide transition with spring overshoot and motion blur.
//!
//! Pushes the outgoing clip out of frame while pulling the incoming clip in along a damped
//! spring/overshoot curve with multi-tap directional shutter blur and mirrored edge padding.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Elastic Slide transition.
pub const ELASTIC_SLIDE_ID: &str = "br.com.bulldog.complements.universum.elastic_slide";

const SLIDE_DIRECTIONS: [&str; 4] = ["Slide Left", "Slide Right", "Slide Up", "Slide Down"];

/// Directional push/slide transition with spring overshoot easing and shutter motion blur.
#[derive(Debug, Default)]
pub struct ElasticSlideTransition;

#[inline]
fn mirror_unit(v: f32) -> f32 {
    let m = v.rem_euclid(2.0);
    if m <= 1.0 { m } else { 2.0 - m }
}

/// Evaluates displacement in `[0..1+]` with configurable anticipation & spring overshoot.
#[inline]
fn elastic_slide_curve(t: f32, overshoot: f32) -> f32 {
    let tc = safe_clamp_f32(t, 0.0, 1.0);
    // Smooth quintic core S-curve.
    let base = tc * tc * tc * (tc * (tc * 6.0 - 15.0) + 10.0);
    // Damped spring oscillation vanishing smoothly at endpoints t=0 and t=1.
    let env = (tc * PI).sin();
    let spring = -(tc * 2.0 * PI).sin() * overshoot * 0.16 * env;
    base + spring
}

#[inline]
fn sample_pair(
    from_img: &LinearFrame,
    to_img: &LinearFrame,
    u: f32,
    v: f32,
    shift: f32,
    dir: usize,
) -> Rgba32F {
    let (su, sv, use_to) = match dir {
        1 => {
            // Slide Right: incoming enters from left.
            let x = u - shift;
            if x >= 0.0 {
                (x, v, false)
            } else {
                (x + 1.0, v, true)
            }
        }
        2 => {
            // Slide Up (OFX Y-up: incoming enters from bottom).
            let y = v - shift;
            if y >= 0.0 {
                (u, y, false)
            } else {
                (u, y + 1.0, true)
            }
        }
        3 => {
            // Slide Down (incoming enters from top).
            let y = v + shift;
            if y <= 1.0 {
                (u, y, false)
            } else {
                (u, y - 1.0, true)
            }
        }
        _ => {
            // Slide Left: incoming enters from right.
            let x = u + shift;
            if x <= 1.0 {
                (x, v, false)
            } else {
                (x - 1.0, v, true)
            }
        }
    };

    let img = if use_to { to_img } else { from_img };
    img.sample_bilinear(mirror_unit(su), mirror_unit(sv), true)
        .sanitized()
}

impl EffectPlugin for ElasticSlideTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ELASTIC_SLIDE_ID.to_owned(),
            label: "Bulldog Elastic Slide".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Four-direction push/slide transition featuring damped spring overshoot easing, mirrored borders, and directional motion blur."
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
                    "Slide Direction",
                    "Direction of the kinetic push motion",
                    0,
                    &SLIDE_DIRECTIONS,
                ),
                ParamDescriptor::double(
                    "overshoot",
                    "Spring Overshoot",
                    "Elastic anticipation and bounce-back amplitude (0.0 = smooth ease)",
                    0.55,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "motion_blur",
                    "Motion Blur",
                    "Directional shutter blur intensity proportional to instantaneous slide speed",
                    0.65,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "seam_glow",
                    "Seam Vignette",
                    "Subtle dark separation shadow along the sliding edge between clips",
                    0.25,
                    0.0,
                    1.0,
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

        let dir = params.get_choice("direction", 0, SLIDE_DIRECTIONS.len());
        let overshoot = params.get_double("overshoot", 0.55, 0.0, 1.5) as f32;
        let motion_blur = params.get_double("motion_blur", 0.65, 0.0, 1.0) as f32;
        let seam_glow = params.get_double("seam_glow", 0.25, 0.0, 1.0) as f32;

        // Precompute multi-tap shutter positions along the elastic curve.
        const TAPS: usize = 9;
        let inv_taps = 1.0 / TAPS as f32;
        let shutter_dt = motion_blur * 0.055;
        let mut shifts = [0.0_f32; TAPS];
        for (i, slot) in shifts.iter_mut().enumerate() {
            let frac = (i as f32 / (TAPS - 1) as f32) - 0.5;
            *slot = elastic_slide_curve(progress + frac * shutter_dt, overshoot);
        }
        let center_shift = elastic_slide_curve(progress, overshoot);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let mut ar = 0.0_f32;
                let mut ag = 0.0_f32;
                let mut ab = 0.0_f32;
                let mut aa = 0.0_f32;

                for &sh in &shifts {
                    let p = sample_pair(from_img, to_img, u, v, sh, dir).premultiply();
                    ar += p.r;
                    ag += p.g;
                    ab += p.b;
                    aa += p.a;
                }

                let mut col =
                    Rgba32F::new(ar * inv_taps, ag * inv_taps, ab * inv_taps, aa * inv_taps)
                        .unpremultiply();

                if seam_glow > 1e-5 {
                    let seam_dist = match dir {
                        1 => (u - center_shift).abs(),
                        2 => (v - center_shift).abs(),
                        3 => (v + center_shift - 1.0).abs(),
                        _ => (u + center_shift - 1.0).abs(),
                    };
                    if seam_dist < 0.04 {
                        let s = 1.0 - seam_dist / 0.04;
                        let shade = (1.0 - s * s * 0.45 * seam_glow).max(0.2);
                        col = Rgba32F::new(col.r * shade, col.g * shade, col.b * shade, col.a);
                    }
                }

                *o = col;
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
    fn elastic_slide_pushes_incoming_clip_and_respects_endpoints() {
        let effect = ElasticSlideTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 16).unwrap();
        let mut to = pool.acquire(32, 16).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.0, 0.0, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.0, 0.0, 1.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 16),
            rod: RectD::new(0.0, 0.0, 32.0, 16.0),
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
        p.insert("motion_blur", ParamValue::Double(0.0));
        p.insert("seam_glow", ParamValue::Double(0.0));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // Slide Left at t=0.5: left side shows red From, right side shows blue To.
        assert!(out.get_pixel(4, 8).unwrap().r > 0.9);
        assert!(out.get_pixel(28, 8).unwrap().b > 0.9);
    }
}
