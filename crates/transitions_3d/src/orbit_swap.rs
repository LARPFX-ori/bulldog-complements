//! **Bulldog Orbit Swap** — Two 3D cards orbiting a central axis to swap foreground and background.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs,
};

use crate::scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, render_quads, smoothstep_cubic,
};

/// OpenFX identifier for the 3D Transitions Orbit Swap plugin.
pub const ORBIT_SWAP_ID: &str = "br.com.bulldog.complements.transitions_3d.orbit_swap";

const ORBIT_AXES: [&str; 2] = ["Horizontal Orbit (Y Axis)", "Vertical Orbit (X Axis)"];
const ORBIT_DIRS: [&str; 2] = ["Clockwise", "Counter-Clockwise"];

/// Circular 3D orbital card-swap transition.
#[derive(Debug, Default)]
pub struct OrbitSwapTransition;

impl EffectPlugin for OrbitSwapTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: ORBIT_SWAP_ID.to_owned(),
            label: "Bulldog Orbit Swap".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Swaps SourceFrom and SourceTo along opposite 3D circular orbital paths with perspective depth scaling and banking tilt."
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
                    "Orbit Plane",
                    "Horizontal carousel orbit or vertical Ferris orbit",
                    0,
                    &ORBIT_AXES,
                ),
                ParamDescriptor::choice(
                    "direction",
                    "Orbit Direction",
                    "Direction of the orbital swap",
                    0,
                    &ORBIT_DIRS,
                ),
                ParamDescriptor::double(
                    "orbit_radius",
                    "Orbit Radius",
                    "3D radius of the circular swap path",
                    1.25,
                    0.4,
                    2.5,
                ),
                ParamDescriptor::double(
                    "bank_angle_deg",
                    "Banking Tilt",
                    "Inward card banking angle at midpoint in degrees",
                    28.0,
                    0.0,
                    65.0,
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
                    "lighting",
                    "Directional Lighting",
                    "Lambert shading contrast during banking and depth travel",
                    0.4,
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

        let axis = params.get_choice("axis", 0, ORBIT_AXES.len());
        let dir = params.get_choice("direction", 0, ORBIT_DIRS.len());
        let radius = params.get_double("orbit_radius", 1.25, 0.4, 2.5) as f32;
        let bank_rad = (params.get_double("bank_angle_deg", 28.0, 0.0, 65.0) as f32).to_radians();
        let perspective = params.get_double("perspective", 0.55, 0.15, 1.2) as f32;
        let lighting = params.get_double("lighting", 0.4, 0.0, 1.0) as f32;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let eased = smoothstep_cubic(t);
        let sign = if dir == 0 { 1.0_f32 } else { -1.0_f32 };
        let phi = eased * PI * sign;
        let (sin_p, cos_p) = phi.sin_cos();

        // Orbit centers: From starts at (0, 0, 0) and orbits to (0, 0, -2r);
        // To starts at (0, 0, -2r) and orbits opposite to arrive at (0, 0, 0).
        let (from_center, to_center) = if axis == 0 {
            (
                Vec3::new(radius * sin_p, 0.0, radius * (cos_p - 1.0)),
                Vec3::new(-radius * sin_p, 0.0, -radius * (cos_p + 1.0)),
            )
        } else {
            (
                Vec3::new(0.0, radius * sin_p, radius * (cos_p - 1.0)),
                Vec3::new(0.0, -radius * sin_p, -radius * (cos_p + 1.0)),
            )
        };

        let bank_from = -bank_rad * sin_p;
        let bank_to = bank_rad * sin_p;

        let make_card = |center: Vec3, bank: f32, source: ClipSource| -> Quad3D {
            let rot = |v: Vec3| -> Vec3 {
                if axis == 0 {
                    v.rot_y(bank)
                } else {
                    v.rot_x(bank)
                }
            };
            let n = rot(Vec3::new(0.0, 0.0, 1.0));
            let depth_dim =
                1.0 - lighting * 0.25 * ((-center.z) / (2.0 * radius).max(0.1)).clamp(0.0, 1.0);
            Quad3D::full_frame(
                center,
                rot(Vec3::new(1.0, 0.0, 0.0)),
                rot(Vec3::new(0.0, 1.0, 0.0)),
                n,
                source,
                directional_shade(n, lighting) * depth_dim,
            )
        };

        let quads = [
            make_card(from_center, bank_from, ClipSource::From),
            make_card(to_center, bank_to, ClipSource::To),
        ];
        let cam = PinholeCamera::from_perspective(perspective, 0.0);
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
    fn orbit_swap_separates_cards_side_by_side_at_midpoint() {
        let effect = OrbitSwapTransition;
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
            *px = Rgba32F::new(0.9, 0.2, 0.1, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.1, 0.4, 0.95, 1.0);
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

        let has_from = out.pixels().iter().any(|p| p.r > 0.3 && p.b < 0.2);
        let has_to = out.pixels().iter().any(|p| p.b > 0.3 && p.r < 0.2);
        assert!(
            has_from && has_to,
            "expected both orbiting cards visible at midpoint"
        );
    }
}
