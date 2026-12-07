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
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, safe_clamp_f32,
};

pub mod scene;

use scene::{
    ClipSource, PinholeCamera, Quad3D, Vec3, directional_shade, push_flip_tile, render_quads,
    smoothstep_cubic,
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
        let face_from = Quad3D::full_frame(
            from_normal,
            transform(Vec3::new(1.0, 0.0, 0.0)),
            transform(Vec3::new(0.0, 1.0, 0.0)),
            from_normal,
            ClipSource::From,
            directional_shade(from_normal, lighting),
        );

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
        let face_to = Quad3D::full_frame(
            transform(b_center),
            transform(b_u),
            transform(b_v),
            to_normal,
            ClipSource::To,
            directional_shade(to_normal, lighting),
        );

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
        let front = Quad3D::full_frame(
            center,
            ex.rot_axis(rot_axis, front_angle),
            ey.rot_axis(rot_axis, front_angle),
            front_n,
            ClipSource::From,
            directional_shade(front_n, lighting),
        );

        let back_n = ez.rot_axis(rot_axis, back_angle);
        let back = Quad3D::full_frame(
            center,
            ex.rot_axis(rot_axis, back_angle),
            ey.rot_axis(rot_axis, back_angle),
            back_n,
            ClipSource::To,
            directional_shade(back_n, lighting),
        );

        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&[front, back], cam, from_img, to_img, output, ctx.abort)
    }
}

/// OpenFX identifier for the 3D Transitions Tile Cascade transition.
pub const TILE_CASCADE_ID: &str = "br.com.bulldog.complements.transitions_3d.tile_cascade";

const TILE_AXES: [&str; 2] = ["Vertical", "Horizontal"];

/// NxM grid of double-sided 3D flipping tiles triggered in a radial wave from a normalized origin.
#[derive(Debug, Default)]
pub struct TileCascadeTransition;

impl EffectPlugin for TileCascadeTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TILE_CASCADE_ID.to_owned(),
            label: "Bulldog Tile Cascade".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Divides the frame into a 3D grid of double-sided tiles that flip 180 degrees in a wave radiating from a chosen origin.".to_owned(),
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
                ParamDescriptor::int(
                    "columns",
                    "Columns",
                    "Number of horizontal 3D tiles",
                    6,
                    2,
                    12,
                ),
                ParamDescriptor::int("rows", "Rows", "Number of vertical 3D tiles", 4, 2, 10),
                ParamDescriptor::point2d(
                    "origin",
                    "Wave Origin",
                    "Normalized point where the tile flip cascade begins",
                    [0.0, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "spread",
                    "Wave Spread",
                    "Fraction of transition duration spent staggering tile start times",
                    0.5,
                    0.0,
                    0.75,
                ),
                ParamDescriptor::choice(
                    "axis",
                    "Flip Axis",
                    "Camera-relative axis around which each tile flips",
                    0,
                    &TILE_AXES,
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
                    "Directional shading strength on turning tiles",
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

        let cols = params.get_int("columns", 6, 2, 12) as u32;
        let rows = params.get_int("rows", 4, 2, 10) as u32;
        let [ox, oy] = params.get_point2d("origin", [0.0, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let spread = params.get_double("spread", 0.5, 0.0, 0.75) as f32;
        let axis_idx = params.get_choice("axis", 0, TILE_AXES.len());
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = if axis_idx == 1 {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let inv_cols = 1.0 / cols as f32;
        let inv_rows = 1.0 / rows as f32;
        let mut max_d = 1e-4_f32;
        for &cx in &[0.0_f32, 1.0] {
            for &cy in &[0.0_f32, 1.0] {
                let d = ((cx - ox) * (cx - ox) + (cy - oy) * (cy - oy)).sqrt();
                max_d = max_d.max(d);
            }
        }
        let duration = (1.0 - spread).max(0.15);

        let mut quads = Vec::with_capacity((cols * rows * 2) as usize);
        for r in 0..rows {
            let v0 = r as f32 * inv_rows;
            let v1 = (r + 1) as f32 * inv_rows;
            let cy = (v0 + v1) * 0.5;
            for c in 0..cols {
                let u0 = c as f32 * inv_cols;
                let u1 = (c + 1) as f32 * inv_cols;
                let cx = (u0 + u1) * 0.5;
                let dist = ((cx - ox) * (cx - ox) + (cy - oy) * (cy - oy)).sqrt();
                let delay = spread * (dist / max_d);
                let local_p = safe_clamp_f32((progress - delay) / duration, 0.0, 1.0);
                push_flip_tile(
                    &mut quads,
                    [u0, v0, u1, v1],
                    rot_axis,
                    1.0,
                    local_p,
                    0.2,
                    lighting,
                );
            }
        }

        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&quads, cam, from_img, to_img, output, ctx.abort)
    }
}

/// OpenFX identifier for the 3D Transitions Slat Turn transition.
pub const SLAT_TURN_ID: &str = "br.com.bulldog.complements.transitions_3d.slat_turn";

const SLAT_ORIENTATIONS: [&str; 2] = ["Vertical", "Horizontal"];

/// Parallel 3D rotating strips flipping 180 degrees in a staggered wave from one edge to the other.
#[derive(Debug, Default)]
pub struct SlatTurnTransition;

impl EffectPlugin for SlatTurnTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SLAT_TURN_ID.to_owned(),
            label: "Bulldog Slat Turn".to_owned(),
            grouping: "Bulldog 3D Transitions".to_owned(),
            description: "Divides the frame into parallel vertical or horizontal 3D strips that rotate 180 degrees in a staggered wave.".to_owned(),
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
                ParamDescriptor::int(
                    "slats",
                    "Slats",
                    "Number of parallel rotating 3D strips",
                    10,
                    2,
                    32,
                ),
                ParamDescriptor::choice(
                    "orientation",
                    "Orientation",
                    "Direction of the strips and their rotation axes",
                    0,
                    &SLAT_ORIENTATIONS,
                ),
                ParamDescriptor::double(
                    "stagger",
                    "Wave Stagger",
                    "Fraction of transition duration spent staggering strips across the frame",
                    0.45,
                    0.0,
                    0.75,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Wave",
                    "Sweep the staggered wave from the opposite edge",
                    false,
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
                    "Directional shading strength on angled strips",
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

        let slats = params.get_int("slats", 10, 2, 32) as u32;
        let horizontal = params.get_choice("orientation", 0, SLAT_ORIENTATIONS.len()) == 1;
        let stagger = params.get_double("stagger", 0.45, 0.0, 0.75) as f32;
        let reverse = params.get_bool("reverse", false);
        let perspective = params.get_double("perspective", 0.55, 0.1, 1.5) as f32;
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;

        let rot_axis = if horizontal {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let sign = if reverse { -1.0 } else { 1.0 };
        let inv_n = 1.0 / slats as f32;
        let denom = (slats.saturating_sub(1)).max(1) as f32;
        let duration = (1.0 - stagger).max(0.15);

        let mut quads = Vec::with_capacity((slats * 2) as usize);
        for i in 0..slats {
            let a = i as f32 * inv_n;
            let b = (i + 1) as f32 * inv_n;
            let uv_rect = if horizontal {
                [0.0, a, 1.0, b]
            } else {
                [a, 0.0, b, 1.0]
            };
            let order = if reverse {
                (slats - 1 - i) as f32 / denom
            } else {
                i as f32 / denom
            };
            let delay = stagger * order;
            let local_p = safe_clamp_f32((progress - delay) / duration, 0.0, 1.0);
            push_flip_tile(&mut quads, uv_rect, rot_axis, sign, local_p, 0.15, lighting);
        }

        let cam = PinholeCamera::from_perspective(perspective, 0.0);
        output.resize_clear(from_img.width(), from_img.height())?;
        render_quads(&quads, cam, from_img, to_img, output, ctx.abort)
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
    vec![
        Box::new(CubeSpinTransition),
        Box::new(PanelFlipTransition),
        Box::new(TileCascadeTransition),
        Box::new(SlatTurnTransition),
    ]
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
    (
        TRANSITIONS_3D_TILE_CASCADE,
        c"br.com.bulldog.complements.transitions_3d.tile_cascade",
        1,
        0,
        || Box::new(TileCascadeTransition)
    ),
    (
        TRANSITIONS_3D_SLAT_TURN,
        c"br.com.bulldog.complements.transitions_3d.slat_turn",
        1,
        0,
        || Box::new(SlatTurnTransition)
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

    #[test]
    fn tile_cascade_propagates_wave_from_origin_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let mut params = ParamSet::defaults_from(&TileCascadeTransition.descriptor().params);
        assert_eq!(
            TileCascadeTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            TileCascadeTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let (w, h) = (32u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        // Wave starts at left (0, 0.5): at t=0.45 left tile already flipped to blue, right still red.
        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("spread", ParamValue::Double(0.6));
        let ctx = RenderContext {
            frame_time: 10.0,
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
        TileCascadeTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let left = out.get_pixel(2, h / 2).unwrap();
        let right = out.get_pixel(w - 3, h / 2).unwrap();
        assert!(left.b > left.r, "left tile should show incoming: {left:?}");
        assert!(
            right.r > right.b,
            "right tile should still show outgoing: {right:?}"
        );
    }

    #[test]
    fn slat_turn_sweeps_strips_in_both_orientations_and_respects_endpoints() {
        use bulldog_core::{BackendKind, NeverAbort, RectD, RectI, Rgba32F};

        let mut params = ParamSet::defaults_from(&SlatTurnTransition.descriptor().params);
        assert_eq!(
            SlatTurnTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            SlatTurnTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let (w, h) = (32u32, 24u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        params.insert("Transition", ParamValue::Double(0.45));
        params.insert("stagger", ParamValue::Double(0.6));
        params.insert("slats", ParamValue::Int(6));
        let ctx = RenderContext {
            frame_time: 5.0,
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
        SlatTurnTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(2, h / 2).unwrap().b > out.get_pixel(2, h / 2).unwrap().r);
        assert!(out.get_pixel(w - 3, h / 2).unwrap().r > out.get_pixel(w - 3, h / 2).unwrap().b);

        // Horizontal strips sweep vertically from bottom to top.
        params.insert("orientation", ParamValue::Choice(1));
        SlatTurnTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(w / 2, 1).unwrap().b > out.get_pixel(w / 2, 1).unwrap().r);
        assert!(out.get_pixel(w / 2, h - 2).unwrap().r > out.get_pixel(w / 2, h - 2).unwrap().b);
    }
}
