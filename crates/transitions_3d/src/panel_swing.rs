//! **Bulldog Panel Swing** — Double 3D doors swinging open on outer hinges to reveal `SourceTo`.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs,
};

use crate::scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, render_quads, smoothstep_cubic,
};

/// OpenFX identifier for the 3D Transitions Panel Swing plugin.
pub const PANEL_SWING_ID: &str = "br.com.bulldog.complements.transitions_3d.panel_swing";

const SWING_MODES: [&str; 2] = [
    "Double Doors (Left / Right)",
    "Split Shutters (Top / Bottom)",
];
const SWING_DIRS: [&str; 2] = ["Open Outward", "Open Inward"];

/// Double 3D hinged doors transition.
#[derive(Debug, Default)]
pub struct PanelSwingTransition;

impl EffectPlugin for PanelSwingTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PANEL_SWING_ID.to_owned(),
            label: "Bulldog Panel Swing".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Splits the outgoing clip into two 3D hinged doors that swing open in perspective while the incoming clip glides forward."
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
                    "orientation",
                    "Door Split",
                    "Vertical left/right double doors or horizontal top/bottom shutters",
                    0,
                    &SWING_MODES,
                ),
                ParamDescriptor::choice(
                    "swing_dir",
                    "Swing Direction",
                    "Swing doors toward the camera (outward) or away (inward)",
                    0,
                    &SWING_DIRS,
                ),
                ParamDescriptor::double(
                    "max_angle_deg",
                    "Swing Angle",
                    "Maximum opening angle of each hinged panel in degrees",
                    108.0,
                    60.0,
                    160.0,
                ),
                ParamDescriptor::double(
                    "to_depth",
                    "Incoming Depth",
                    "Starting Z recession of SourceTo behind the opening doors",
                    0.65,
                    0.0,
                    2.0,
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
                    "Lambert shading contrast on swinging doors and recessed incoming clip",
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

        let orientation = params.get_choice("orientation", 0, SWING_MODES.len());
        let swing_dir = params.get_choice("swing_dir", 0, SWING_DIRS.len());
        let max_angle =
            (params.get_double("max_angle_deg", 108.0, 60.0, 160.0) as f32).to_radians();
        let to_depth = params.get_double("to_depth", 0.65, 0.0, 2.0) as f32;
        let perspective = params.get_double("perspective", 0.55, 0.15, 1.2) as f32;
        let lighting = params.get_double("lighting", 0.45, 0.0, 1.0) as f32;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let eased = smoothstep_cubic(t);
        let dir_sign = if swing_dir == 0 { 1.0_f32 } else { -1.0_f32 };
        let open_angle = eased * max_angle;

        let mut quads = Vec::with_capacity(3);

        // Incoming clip advances cleanly from z = -to_depth to z = 0.0 (avoiding z-fighting with doors).
        let to_z = -to_depth * (1.0 - eased) - 0.002 * (1.0 - eased);
        let to_shade = 1.0 - lighting * 0.35 * (1.0 - eased);
        quads.push(Quad3D::full_frame(
            Vec3::new(0.0, 0.0, to_z),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            ClipSource::To,
            to_shade,
        ));

        if orientation == 0 {
            // Left door hinged at x = -1.0, Right door hinged at x = +1.0.
            let left_ang = -dir_sign * open_angle;
            let right_ang = dir_sign * open_angle;

            let left_u = Vec3::new(0.5, 0.0, 0.0).rot_y(left_ang);
            let left_n = Vec3::new(0.0, 0.0, 1.0).rot_y(left_ang);
            let left_center = Vec3::new(-1.0, 0.0, 0.0).add_scaled(left_u, 1.0);
            quads.push(Quad3D::sub_rect(
                left_center,
                left_u,
                Vec3::new(0.0, 1.0, 0.0),
                left_n,
                [0.0, 0.0, 0.5, 1.0],
                ClipSource::From,
                directional_shade(left_n, lighting),
            ));

            let right_u = Vec3::new(0.5, 0.0, 0.0).rot_y(right_ang);
            let right_n = Vec3::new(0.0, 0.0, 1.0).rot_y(right_ang);
            let right_center = Vec3::new(1.0, 0.0, 0.0).add_scaled(right_u, -1.0);
            quads.push(Quad3D::sub_rect(
                right_center,
                right_u,
                Vec3::new(0.0, 1.0, 0.0),
                right_n,
                [0.5, 0.0, 1.0, 1.0],
                ClipSource::From,
                directional_shade(right_n, lighting),
            ));
        } else {
            // Bottom shutter hinged at y = -1.0, Top shutter hinged at y = +1.0.
            let bot_ang = dir_sign * open_angle;
            let top_ang = -dir_sign * open_angle;

            let bot_v = Vec3::new(0.0, 0.5, 0.0).rot_x(bot_ang);
            let bot_n = Vec3::new(0.0, 0.0, 1.0).rot_x(bot_ang);
            let bot_center = Vec3::new(0.0, -1.0, 0.0).add_scaled(bot_v, 1.0);
            quads.push(Quad3D::sub_rect(
                bot_center,
                Vec3::new(1.0, 0.0, 0.0),
                bot_v,
                bot_n,
                [0.0, 0.0, 1.0, 0.5],
                ClipSource::From,
                directional_shade(bot_n, lighting),
            ));

            let top_v = Vec3::new(0.0, 0.5, 0.0).rot_x(top_ang);
            let top_n = Vec3::new(0.0, 0.0, 1.0).rot_x(top_ang);
            let top_center = Vec3::new(0.0, 1.0, 0.0).add_scaled(top_v, -1.0);
            quads.push(Quad3D::sub_rect(
                top_center,
                Vec3::new(1.0, 0.0, 0.0),
                top_v,
                top_n,
                [0.0, 0.5, 1.0, 1.0],
                ClipSource::From,
                directional_shade(top_n, lighting),
            ));
        }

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
    fn panel_swing_opens_center_revealing_to_clip() {
        let effect = PanelSwingTransition;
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
            *px = Rgba32F::new(0.1, 0.8, 0.2, 1.0);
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
        let edge = out.get_pixel(1, 12).expect("edge");
        assert!(
            center.g > center.r,
            "center should reveal green To clip: {center:?}"
        );
        assert!(
            edge.r > edge.g,
            "outer edge should still show red From door: {edge:?}"
        );
    }
}
