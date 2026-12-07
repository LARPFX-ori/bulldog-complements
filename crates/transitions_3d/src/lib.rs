//! **Bulldog 3D Transitions** — True perspective 3D spatial transitions operating in
//! `OfxImageEffectContextTransition` with normalized `Transition` progress (`0.0..=1.0`).

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use core::f32::consts::{FRAC_PI_2, PI};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs,
};

pub mod scene;

use scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, render_quads, smoothstep_cubic,
};

/// OpenFX identifier for the 3D Transitions Cube Spin transition.
pub const CUBE_SPIN_ID: &str = "br.com.bulldog.complements.transitions_3d.cube_spin";

/// Analytic perspective 3D cube rotation transition between `SourceFrom` and `SourceTo`
/// with directional shading and smooth edge depth sorting.
#[derive(Debug, Default)]
pub struct CubeSpinTransition;

impl EffectPlugin for CubeSpinTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CUBE_SPIN_ID.to_owned(),
            label: "Bulldog 3D Cube Spin".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Perspective 3D rotating cube transition between outgoing and incoming clips with directional shading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "direction",
                    "Direction",
                    "Axis and sense of 3D cube rotation",
                    0,
                    &["Left", "Right", "Up", "Down"],
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on angled faces",
                    0.35,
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
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let direction = params.get_choice("direction", 0, 4);
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        // Smooth ease-in-out curve for cinematic inertia
        let eased = smoothstep_cubic(progress);
        let angle = eased * FRAC_PI_2;

        // Place camera along +Z looking towards origin; unit cube spans [-1, 1]^3 rotated around origin.
        let cam = PinholeCamera::from_perspective(perspective, 1.0);

        let transform = |v: Vec3| -> Vec3 {
            match direction {
                0 => v.rot_y(-angle), // Left
                1 => v.rot_y(angle),  // Right
                2 => v.rot_x(angle),  // Up
                _ => v.rot_x(-angle), // Down
            }
        };

        // Face A (SourceFrom): starts on +Z face (z = +1).
        let from_normal = transform(Vec3::new(0.0, 0.0, 1.0));
        let face_from = Quad3D {
            center: from_normal,
            u_axis: transform(Vec3::new(1.0, 0.0, 0.0)),
            v_axis: transform(Vec3::new(0.0, 1.0, 0.0)),
            normal: from_normal,
            source: ClipSource::From,
            shade: directional_shade(from_normal, lighting),
        };

        // Face B (SourceTo): orthogonal adjacent face rotating into view.
        let (b_center, b_u, b_v, b_n) = match direction {
            0 => (
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, -1.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
            ),
            1 => (
                Vec3::new(-1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(-1.0, 0.0, 0.0),
            ),
            2 => (
                Vec3::new(0.0, -1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(0.0, -1.0, 0.0),
            ),
            _ => (
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, -1.0),
                Vec3::new(0.0, 1.0, 0.0),
            ),
        };
        let to_normal = transform(b_n);
        let face_to = Quad3D {
            center: transform(b_center),
            u_axis: transform(b_u),
            v_axis: transform(b_v),
            normal: to_normal,
            source: ClipSource::To,
            shade: directional_shade(to_normal, lighting),
        };

        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(
            &[face_from, face_to],
            cam,
            from_img,
            to_img,
            output,
            ctx.abort,
        )
    }
}

/// OpenFX identifier for the 3D Transitions Panel Flip transition.
pub const PANEL_FLIP_ID: &str = "br.com.bulldog.complements.transitions_3d.panel_flip";

const FLIP_AXES: [&str; 3] = ["Vertical", "Horizontal", "Diagonal"];

/// Single double-sided 3D panel flipping 180 degrees from `SourceFrom` to `SourceTo`.
#[derive(Debug, Default)]
pub struct PanelFlipTransition;

impl EffectPlugin for PanelFlipTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PANEL_FLIP_ID.to_owned(),
            label: "Bulldog Panel Flip".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Rotates a double-sided 3D panel 180 degrees around a camera-relative vertical, horizontal, or diagonal axis with depth pull-back and shading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "axis",
                    "Axis",
                    "Camera-relative axis around which the panel flips",
                    0,
                    &FLIP_AXES,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Direction",
                    "Invert the sense of the 180-degree rotation",
                    false,
                ),
                ParamDescriptor::double(
                    "pull_back",
                    "Depth Pull-Back",
                    "Distance the panel retreats mid-flip so corners remain framed",
                    0.35,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "perspective",
                    "Perspective",
                    "Camera perspective depth factor",
                    0.55,
                    0.1,
                    1.5,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Lighting",
                    "Directional shading strength on the tilted panel",
                    0.35,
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
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let axis_idx = params.get_choice("axis", 0, FLIP_AXES.len());
        let reverse = params.get_bool("reverse", false);
        let pull_back = params.get_double("pull_back", 0.35, 0.0, 1.5) as f32;
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = match axis_idx {
            1 => Vec3::new(1.0, 0.0, 0.0),
            2 => Vec3::new(1.0, 1.0, 0.0).normalized(),
            _ => Vec3::new(0.0, 1.0, 0.0),
        };
        let sign = if reverse { -1.0 } else { 1.0 };
        let eased = smoothstep_cubic(progress);
        let front_angle = eased * PI * sign;
        // Back face lands right-side up and unmirrored when `eased == 1.0`.
        let back_angle = (eased - 1.0) * PI * sign;
        let center = Vec3::new(0.0, 0.0, -pull_back * (eased * PI).sin());
        let cam = PinholeCamera::from_perspective(perspective, 0.0);

        let ex = Vec3::new(1.0, 0.0, 0.0);
        let ey = Vec3::new(0.0, 1.0, 0.0);
        let ez = Vec3::new(0.0, 0.0, 1.0);

        let front_n = ez.rot_axis(rot_axis, front_angle);
        let front = Quad3D {
            center,
            u_axis: ex.rot_axis(rot_axis, front_angle),
            v_axis: ey.rot_axis(rot_axis, front_angle),
            normal: front_n,
            source: ClipSource::From,
            shade: directional_shade(front_n, lighting),
        };

        let back_n = ez.rot_axis(rot_axis, back_angle);
        let back = Quad3D {
            center,
            u_axis: ex.rot_axis(rot_axis, back_angle),
            v_axis: ey.rot_axis(rot_axis, back_angle),
            normal: back_n,
            source: ClipSource::To,
            shade: directional_shade(back_n, lighting),
        };

        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&[front, back], cam, from_img, to_img, output, ctx.abort)
    }
}

/// Returns static descriptors for every plugin in the 3D Transitions suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the 3D Transitions suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![Box::new(CubeSpinTransition), Box::new(PanelFlipTransition)]
}

bulldog_ofx::register_ofx_suite!(
    (
        TRANSITIONS_3D_CUBE_SPIN,
        c"br.com.bulldog.complements.transitions_3d.cube_spin",
        1,
        0,
        || Box::new(CubeSpinTransition)
    ),
    (
        TRANSITIONS_3D_PANEL_FLIP,
        c"br.com.bulldog.complements.transitions_3d.panel_flip",
        1,
        0,
        || Box::new(PanelFlipTransition)
    ),
);

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use std::collections::BTreeMap;

    use bulldog_core::{ParamValue, PixelFormat, PreMultiplication};
    use bulldog_ofx::mock_host::{MockImageSpec, MockLifecycleRequest, run_mock_lifecycle};
    use bulldog_ofx::{K_OFX_STAT_OK, validate_suite};

    use super::*;

    #[test]
    fn cube_spin_ofx_transition_lifecycle_and_identity_endpoints() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let w = 32u32;
        let h = 32u32;
        let mut red = vec![0u8; (w * h * 4) as usize];
        let mut blue = vec![0u8; (w * h * 4) as usize];
        for px in red.chunks_exact_mut(4) {
            px.copy_from_slice(&[240, 20, 20, 255]);
        }
        for px in blue.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 40, 240, 255]);
        }

        let run_at = |progress: f64| {
            let mut clips = BTreeMap::new();
            clips.insert(
                "SourceFrom".to_owned(),
                MockImageSpec::tightly_packed(
                    red.clone(),
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            clips.insert(
                "SourceTo".to_owned(),
                MockImageSpec::tightly_packed(
                    blue.clone(),
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            clips.insert(
                "Output".to_owned(),
                MockImageSpec::tightly_packed(
                    vec![0u8; (w * h * 4) as usize],
                    w,
                    h,
                    PixelFormat::Rgba8,
                    PreMultiplication::Opaque,
                ),
            );
            let mut overrides = BTreeMap::new();
            overrides.insert("Transition".to_owned(), ParamValue::Double(progress));
            // SAFETY: `OfxGetPlugin(0)` returns a valid static descriptor.
            unsafe {
                run_mock_lifecycle(
                    ofx_plugin(0),
                    MockLifecycleRequest {
                        context: EffectContext::Transition,
                        time: progress * 30.0,
                        clips,
                        param_overrides: overrides,
                        aborted: false,
                    },
                )
            }
            .unwrap()
        };

        let r0 = run_at(0.0);
        assert_eq!(r0.render_status, K_OFX_STAT_OK);
        assert_eq!(r0.is_identity_clip.as_deref(), Some("SourceFrom"));
        assert_eq!(r0.output_bytes, red);

        let r1 = run_at(1.0);
        assert_eq!(r1.render_status, K_OFX_STAT_OK);
        assert_eq!(r1.is_identity_clip.as_deref(), Some("SourceTo"));
        assert_eq!(r1.output_bytes, blue);

        // At midpoint (0.5), left side shows outgoing red face and right side shows incoming blue face
        let r_mid = run_at(0.5);
        assert_eq!(r_mid.render_status, K_OFX_STAT_OK);
        assert!(r_mid.is_identity_clip.is_none());
        let left_px = ((16 * w + 8) * 4) as usize;
        let right_px = ((16 * w + 24) * 4) as usize;
        assert!(r_mid.output_bytes[left_px] > r_mid.output_bytes[left_px + 2]);
        assert!(r_mid.output_bytes[right_px + 2] > r_mid.output_bytes[right_px]);
    }

    #[test]
    fn panel_flip_switches_faces_lands_unmirrored_and_survives_edge_on() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let (w, h) = (24u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        for y in 0..h {
            for x in 0..w {
                // Asymmetric gradient: R increases right, G increases up.
                to.set_pixel(
                    x,
                    y,
                    Rgba32F::new(
                        (x as f32 + 0.5) / w as f32,
                        (y as f32 + 0.5) / h as f32,
                        0.9,
                        1.0,
                    ),
                );
            }
        }

        let mut render = |progress: f64, axis: usize| {
            let mut params = ParamSet::defaults_from(&PanelFlipTransition.descriptor().params);
            params.insert("Transition", ParamValue::Double(progress));
            params.insert("axis", ParamValue::Choice(axis));
            params.insert("lighting", ParamValue::Double(0.0));
            let ctx = RenderContext {
                frame_time: progress * 30.0,
                render_scale: [1.0, 1.0],
                bounds: RectI::new(0, 0, w as i32, h as i32),
                rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
                color_space: bulldog_core::ColorSpace::Linear,
                premult: PreMultiplication::UnPreMultiplied,
                backend: BackendKind::Cpu,
                abort: &NeverAbort,
            };
            let inputs = RenderInputs {
                source: None,
                source_from: Some(&from),
                source_to: Some(&to),
            };
            let mut out = pool.acquire(1, 1).unwrap();
            PanelFlipTransition
                .render(&inputs, &mut out, &params, &ctx, &mut pool)
                .unwrap();
            out
        };

        // Identity endpoints.
        let mut id_params = ParamSet::defaults_from(&PanelFlipTransition.descriptor().params);
        assert_eq!(
            PanelFlipTransition.is_identity(&id_params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        id_params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            PanelFlipTransition.is_identity(&id_params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        // First half shows From (red), second half shows To (blue), edge-on (0.5) is finite & transparent.
        let early = render(0.25, 0);
        let center_early = early.get_pixel(w / 2, h / 2).unwrap();
        assert!(center_early.r > 0.8 && center_early.b < 0.2);

        let edge_on = render(0.5, 0);
        assert!(
            edge_on
                .pixels()
                .iter()
                .all(|p| p.r.is_finite() && p.a.is_finite())
        );
        assert_eq!(
            edge_on.get_pixel(w / 2, h / 2).unwrap(),
            Rgba32F::TRANSPARENT
        );

        // Near completion (0.995), every axis lands right-side up and unmirrored.
        for axis in 0..FLIP_AXES.len() {
            let late = render(0.995, axis);
            let left = late.get_pixel(3, h / 2).unwrap();
            let right = late.get_pixel(w - 4, h / 2).unwrap();
            let bottom = late.get_pixel(w / 2, 3).unwrap();
            let top = late.get_pixel(w / 2, h - 4).unwrap();
            assert!(right.r > left.r + 0.4, "axis {axis} mirrored X");
            assert!(top.g > bottom.g + 0.4, "axis {axis} flipped Y");
        }
    }
}
