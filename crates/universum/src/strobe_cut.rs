//! **Bulldog Strobe Cut** — Rhythmic alternating From/To flicker transition with exposure pulse.
//!
//! Deterministically alternates between `SourceFrom` and `SourceTo` at a configurable
//! strobe cadence (constant or accelerating), optionally injecting bright exposure flash pulses
//! at every cut edge.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Strobe Cut rhythmic transition.
pub const STROBE_CUT_ID: &str = "br.com.bulldog.complements.universum.strobe_cut";

/// Rhythmic alternating From/To flicker cut transition with optional exposure strobe pulse.
#[derive(Debug, Default)]
pub struct StrobeCutTransition;

impl EffectPlugin for StrobeCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: STROBE_CUT_ID.to_owned(),
            label: "Bulldog Strobe Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic rhythmic alternating flicker cut between outgoing and incoming clips with configurable strobe rate, acceleration, and exposure flash."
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
                ParamDescriptor::int(
                    "strobe_cycles",
                    "Strobe Flips",
                    "Number of rhythmic alternating From/To switches across the transition",
                    7,
                    2,
                    24,
                ),
                ParamDescriptor::double(
                    "acceleration",
                    "Tempo Ramp",
                    "Accelerates flip cadence toward the middle of the transition",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "flash_pulse",
                    "Flash Pulse",
                    "Additive exposure burst peaking at each strobe transition (0.0 = hard cut only)",
                    0.40,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "flash_color",
                    "Flash Tint",
                    "Linear color tint of the strobe flash pulse",
                    [1.0, 0.96, 0.88, 1.0],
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

        let cycles = params.get_int("strobe_cycles", 7, 2, 24) as f32;
        let accel = params.get_double("acceleration", 0.45, 0.0, 1.0) as f32;
        let flash_pulse = params.get_double("flash_pulse", 0.40, 0.0, 2.0) as f32;
        let [fr, fg, fb, _] = params.get_rgba("flash_color", [1.0, 0.96, 0.88, 1.0]);

        // Warped monotonic phase accelerates flips near midpoint while remaining 100% deterministic.
        let s_curve = progress - (progress * 2.0 * PI).sin() / (2.0 * PI) * accel * 0.65;
        let phase = safe_clamp_f32(s_curve, 0.0, 1.0) * cycles;
        let step_idx = phase.floor() as u32;
        let local_frac = phase.fract();

        // Duty cycle shifts progressively from From (early) toward To (late) across each strobe slice.
        let duty = safe_clamp_f32(0.2 + 0.6 * progress, 0.15, 0.85);
        let show_to = if step_idx % 2 == 1 {
            local_frac < (1.0 - duty * 0.35)
        } else {
            local_frac > (1.0 - duty)
        };

        // Brief flash pulse spikes at each flip boundary, modulated by global sin(pi * t).
        let env = (progress * PI).sin().max(0.0);
        let edge_proximity = (1.0 - (local_frac.min(1.0 - local_frac) * 6.0).min(1.0)).powi(2);
        let flash_add = flash_pulse * env * (0.28 + 0.72 * edge_proximity);

        let active_img = if show_to { to_img } else { from_img };

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = active_img.sample_bilinear(u, v, true).sanitized();
                if flash_add <= 1e-5 {
                    *o = base;
                } else {
                    *o = Rgba32F::new(
                        base.r.max(0.0) + flash_add * fr.max(0.0),
                        base.g.max(0.0) + flash_add * fg.max(0.0),
                        base.b.max(0.0) + flash_add * fb.max(0.0),
                        base.a,
                    );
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
    fn strobe_cut_alternates_between_clips_deterministically_and_respects_endpoints() {
        let effect = StrobeCutTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(16, 16).unwrap();
        let mut to = pool.acquire(16, 16).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.9, 0.05, 0.05, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.05, 0.05, 0.9, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 16, 16),
            rod: RectD::new(0.0, 0.0, 16.0, 16.0),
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

        let mut saw_from = false;
        let mut saw_to = false;
        for step in 1..20 {
            let mut active = ParamSet::defaults_from(&effect.descriptor().params);
            active.insert("Transition", ParamValue::Double(f64::from(step) / 20.0));
            active.insert("flash_pulse", ParamValue::Double(0.0));
            effect
                .render(&inputs, &mut out, &active, &ctx, &mut pool)
                .unwrap();
            let px = out.get_pixel(8, 8).unwrap();
            if px.r > 0.7 && px.b < 0.2 {
                saw_from = true;
            }
            if px.b > 0.7 && px.r < 0.2 {
                saw_to = true;
            }
        }
        assert!(
            saw_from && saw_to,
            "strobe cut should alternate between From and To"
        );
    }
}
