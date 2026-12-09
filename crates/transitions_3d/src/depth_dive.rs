//! **Bulldog Depth Dive** — Perspective Z-axis camera push through `SourceFrom` into `SourceTo`.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

use crate::scene::{PinholeCamera, smoothstep_cubic};

/// OpenFX identifier for the 3D Transitions Depth Dive plugin.
pub const DEPTH_DIVE_ID: &str = "br.com.bulldog.complements.transitions_3d.depth_dive";

const DIVE_DIRS: [&str; 2] = ["Push In (Forward)", "Pull Out (Backward)"];

/// Perspective Z-axis camera fly-through transition.
#[derive(Debug, Default)]
pub struct DepthDiveTransition;

impl EffectPlugin for DepthDiveTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DEPTH_DIVE_ID.to_owned(),
            label: "Bulldog Depth Dive".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Pushes the 3D perspective camera forward along Z through the outgoing clip while the incoming clip emerges from depth."
                .to_owned(),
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
                ParamDescriptor::choice(
                    "direction",
                    "Camera Motion",
                    "Push forward through SourceFrom or pull back revealing SourceTo",
                    0,
                    &DIVE_DIRS,
                ),
                ParamDescriptor::double(
                    "depth_span",
                    "Depth Distance",
                    "3D Z separation between outgoing and incoming planes",
                    1.6,
                    0.4,
                    4.0,
                ),
                ParamDescriptor::double(
                    "roll_deg",
                    "Camera Roll",
                    "Subtle Z-axis camera roll peak at the midpoint in degrees",
                    8.0,
                    -45.0,
                    45.0,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective foreshortening depth",
                    0.6,
                    0.15,
                    1.2,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let t = params.get_double("Transition", 0.0, 0.0, 1.0);
        if t <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if t >= 1.0 - 1e-6 {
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
        let Some(from) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let t = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if t <= 1e-6 {
            return output.copy_from(from);
        }
        if t >= 1.0 - 1e-6 {
            return output.copy_from(to);
        }

        let dir = params.get_choice("direction", 0, DIVE_DIRS.len());
        let depth_span = params.get_double("depth_span", 1.6, 0.4, 4.0) as f32;
        let roll_max = (params.get_double("roll_deg", 8.0, -45.0, 45.0) as f32).to_radians();
        let perspective = params.get_double("perspective", 0.6, 0.15, 1.2) as f32;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let eased = smoothstep_cubic(t);
        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        let focal = cam.focal.max(0.25);

        // Compute exact pinhole scale factor s = focal / (focal - z) for each plane.
        let (from_scale, to_scale, from_opacity, to_opacity) = if dir == 0 {
            // Push In: From moves toward camera (scale grows smoothly) and fades out;
            // To advances from z = -depth_span to z = 0.
            let from_z = (focal * 0.72) * eased;
            let s_from = safe_div_f32(focal, (focal - from_z).max(0.15), 4.0);
            let to_z = -depth_span * (1.0 - eased);
            let s_to = safe_div_f32(focal, focal - to_z, 1.0);
            let op_from = 1.0 - smoothstep_cubic(safe_clamp_f32((eased - 0.15) / 0.75, 0.0, 1.0));
            let op_to = smoothstep_cubic(safe_clamp_f32(eased / 0.65, 0.0, 1.0));
            (s_from, s_to, op_from, op_to)
        } else {
            // Pull Out: From recedes into depth (shrinks); To enters from behind camera.
            let from_z = -depth_span * eased;
            let s_from = safe_div_f32(focal, focal - from_z, 1.0);
            let to_z = (focal * 0.72) * (1.0 - eased);
            let s_to = safe_div_f32(focal, (focal - to_z).max(0.15), 4.0);
            let op_from = 1.0 - smoothstep_cubic(safe_clamp_f32((eased - 0.35) / 0.65, 0.0, 1.0));
            let op_to = smoothstep_cubic(safe_clamp_f32((eased - 0.10) / 0.75, 0.0, 1.0));
            (s_from, s_to, op_from, op_to)
        };

        let roll = roll_max * (eased * core::f32::consts::PI).sin();
        let (sin_r, cos_r) = roll.sin_cos();

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let inv_s_from = safe_div_f32(1.0, from_scale, 1.0);
        let inv_s_to = safe_div_f32(1.0, to_scale, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let sy = ((y as f32 + 0.5) * inv_h) * 2.0 - 1.0;
            for (x, dst_px) in out_row.iter_mut().enumerate() {
                let sx = ((x as f32 + 0.5) * inv_w) * 2.0 - 1.0;

                // Apply Z camera roll in NDC space.
                let rx = sx * cos_r - sy * sin_r;
                let ry = sx * sin_r + sy * cos_r;

                let fu = rx * inv_s_from * 0.5 + 0.5;
                let fv = ry * inv_s_from * 0.5 + 0.5;
                let tu = rx * inv_s_to * 0.5 + 0.5;
                let tv = ry * inv_s_to * 0.5 + 0.5;

                let mut pf = from.sample_bilinear(fu, fv, false).sanitized();
                pf.a *= from_opacity;
                let mut pt = to.sample_bilinear(tu, tv, false).sanitized();
                pt.a *= to_opacity;

                *dst_px = if dir == 0 {
                    // Push In: outgoing From sits in front of incoming To.
                    pf.over(pt)
                } else {
                    // Pull Out: incoming To sits in front of receding From.
                    pt.over(pf)
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI, Rgba32F,
    };
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn depth_dive_respects_endpoints_and_blends_midpoint() {
        let effect = DepthDiveTransition;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let mut from = LinearFrame::try_new(32, 24).expect("from");
        let mut to = LinearFrame::try_new(32, 24).expect("to");
        for px in from.pixels_mut() {
            *px = Rgba32F::new(0.8, 0.1, 0.1, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.2, 0.9, 1.0);
        }

        params.insert("Transition", ParamValue::Double(0.5));
        let mut out = LinearFrame::try_new(32, 24).expect("out");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out,
                &params,
                &test_ctx(32, 24),
                &mut pool,
            )
            .expect("render mid");

        let center = out.get_pixel(16, 12).expect("center");
        assert!(
            center.r > 0.2 && center.b > 0.2,
            "expected blended depth dive center: {center:?}"
        );
    }
}
