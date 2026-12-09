//! **Bulldog Prism Roll** — Triangular 3D prism rotating 120° between `SourceFrom` and `SourceTo`.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, safe_clamp_f32,
};

use crate::scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, render_quads, smoothstep_cubic,
};

/// OpenFX identifier for the 3D Transitions Prism Roll plugin.
pub const PRISM_ROLL_ID: &str = "br.com.bulldog.complements.transitions_3d.prism_roll";

const ROLL_AXES: [&str; 2] = ["Horizontal (Y Axis)", "Vertical (X Axis)"];
const ROLL_DIRS: [&str; 2] = ["Forward", "Reverse"];

/// Triangular 3D prism rotation transition.
#[derive(Debug, Default)]
pub struct PrismRollTransition;

impl EffectPlugin for PrismRollTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PRISM_ROLL_ID.to_owned(),
            label: "Bulldog Prism Roll".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Triangular 3D prism rotating 120 degrees in perspective with directional Lambert shading."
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
                    "axis",
                    "Roll Axis",
                    "Orientation of the triangular prism rotation axis",
                    0,
                    &ROLL_AXES,
                ),
                ParamDescriptor::choice(
                    "direction",
                    "Direction",
                    "Clockwise or counter-clockwise prism roll",
                    0,
                    &ROLL_DIRS,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective foreshortening depth",
                    0.55,
                    0.15,
                    1.2,
                ),
                ParamDescriptor::double(
                    "pull_back",
                    "Midpoint Pullback",
                    "Optional camera recession at midpoint so prism corners stay comfortably framed",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Directional Lighting",
                    "Lambert shading contrast on angled prism faces",
                    0.45,
                    0.0,
                    1.0,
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

        let axis = params.get_choice("axis", 0, ROLL_AXES.len());
        let dir = params.get_choice("direction", 0, ROLL_DIRS.len());
        let perspective = params.get_double("perspective", 0.55, 0.15, 1.2) as f32;
        let pull_back = params.get_double("pull_back", 0.22, 0.0, 1.0) as f32;
        let lighting = params.get_double("lighting", 0.45, 0.0, 1.0) as f32;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        // Equilateral triangle apothem for face half-width 1.0: 1 / sqrt(3).
        let apothem = 1.0_f32 / 3.0_f32.sqrt();
        let eased = smoothstep_cubic(t);
        let sign = if dir == 0 { 1.0_f32 } else { -1.0_f32 };
        let sweep = TAU / 3.0; // 120 degrees

        let from_angle = sign * eased * sweep;
        let to_angle = from_angle - sign * sweep;
        let z_pull = -pull_back * safe_clamp_f32((eased * core::f32::consts::PI).sin(), 0.0, 1.0);

        let rot = |v: Vec3, a: f32| -> Vec3 { if axis == 0 { v.rot_y(a) } else { v.rot_x(a) } };

        let make_face = |angle: f32, source: ClipSource| -> Quad3D {
            let normal = rot(Vec3::new(0.0, 0.0, 1.0), angle);
            let center = rot(Vec3::new(0.0, 0.0, apothem), angle)
                .add_scaled(Vec3::new(0.0, 0.0, 1.0), z_pull);
            Quad3D::full_frame(
                center,
                rot(Vec3::new(1.0, 0.0, 0.0), angle),
                rot(Vec3::new(0.0, 1.0, 0.0), angle),
                normal,
                source,
                directional_shade(normal, lighting),
            )
        };

        let quads = [
            make_face(from_angle, ClipSource::From),
            make_face(to_angle, ClipSource::To),
        ];
        let cam = PinholeCamera::from_perspective(perspective, apothem);
        render_quads(&quads, cam, from, to, output, ctx.abort)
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
    fn prism_roll_shows_both_faces_at_midpoint_and_respects_endpoints() {
        let effect = PrismRollTransition;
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
            *px = Rgba32F::new(0.9, 0.1, 0.1, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.1, 0.9, 1.0);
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

        let has_red = out.pixels().iter().any(|p| p.r > 0.3 && p.b < 0.2);
        let has_blue = out.pixels().iter().any(|p| p.b > 0.3 && p.r < 0.2);
        assert!(
            has_red && has_blue,
            "expected both prism faces visible at midpoint"
        );
    }
}
